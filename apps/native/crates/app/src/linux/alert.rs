//! GPUI alert presenter on Linux. Product code owns the portable blueprint;
//! this host owns modal placement, focus and keyboard-equivalent dispatch.

use crate::linux::sheet::EmbeddedModalHost;
use crate::seams::alert::{Alert, AlertHandle, AlertHost, AlertOutcome, AlertStyle, Key, keyed};
use crate::seams::modal::{ModalContentFactory, ModalHost, ModalId, ModalPlacement};
use crate::seams::window::WindowRef;
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text};
use pm_shell::kit::{Button as KitButton, Kit, Recipes};
use pm_shell::motion::Motion;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

fn linux_copy(text: &str) -> String {
    let text = text
        .replace("Show in Finder", "Show in Files")
        .replace("in Finder", "in Files")
        .replace("Finder", "Files")
        .replace("on this Mac", "on this computer")
        .replace("this Mac", "this computer");
    pm_shell::strings::key_names(&text).into_owned()
}

#[derive(Clone)]
struct ButtonVisual {
    label: String,
    default: bool,
    destructive: bool,
}

#[derive(Clone)]
struct AlertVisual {
    message: String,
    informative: String,
    critical: bool,
    buttons: Vec<ButtonVisual>,
    suppression: Option<(String, bool)>,
}

trait AlertState {
    fn owner_key(&self) -> u64;
    fn visual(&self) -> AlertVisual;
    fn notice(&self) -> bool;
    fn press_index(&self, index: usize) -> bool;
    fn press_key(&self, key: Key) -> bool;
    fn press_default(&self) -> bool;
    fn dismiss(&self);
    fn toggle_suppression(&self);
    fn capture_focus(&self, focus: Option<FocusHandle>);
    fn return_focus(&self) -> Option<FocusHandle>;
    fn focus_captured(&self) -> bool;
    fn focus_taken(&self) -> bool;
    fn mark_focus_taken(&self);
}

struct AlertStateImpl<A: Clone + 'static> {
    owner: WindowRef,
    alert: Alert<A>,
    sender: RefCell<Option<async_channel::Sender<Option<AlertOutcome<A>>>>>,
    suppressed: RefCell<Option<bool>>,
    return_focus: RefCell<Option<FocusHandle>>,
    focus_captured: Cell<bool>,
    focus_taken: Cell<bool>,
}

impl<A: Clone + 'static> AlertStateImpl<A> {
    fn new(
        owner: WindowRef,
        alert: Alert<A>,
        sender: async_channel::Sender<Option<AlertOutcome<A>>>,
    ) -> Self {
        let suppressed = alert.suppression.as_ref().map(|s| s.checked);
        let mut alert = alert;
        alert.buttons = keyed(&alert.buttons);
        Self {
            owner,
            alert,
            sender: RefCell::new(Some(sender)),
            suppressed: RefCell::new(suppressed),
            return_focus: RefCell::new(None),
            focus_captured: Cell::new(false),
            focus_taken: Cell::new(false),
        }
    }

    fn send(&self, outcome: Option<AlertOutcome<A>>) {
        if let Some(sender) = self.sender.borrow_mut().take() {
            let _ = sender.try_send(outcome);
        }
    }
}

impl<A: Clone + 'static> AlertState for AlertStateImpl<A> {
    fn owner_key(&self) -> u64 {
        self.owner.key()
    }

    fn visual(&self) -> AlertVisual {
        AlertVisual {
            message: linux_copy(&self.alert.message),
            informative: linux_copy(&self.alert.informative),
            critical: self.alert.style == AlertStyle::Critical,
            buttons: self
                .alert
                .buttons
                .iter()
                .map(|button| ButtonVisual {
                    label: linux_copy(button.label.as_ref()),
                    default: button.default,
                    destructive: button.destructive,
                })
                .collect(),
            suppression: self.alert.suppression.as_ref().map(|suppression| {
                (
                    linux_copy(suppression.label.as_ref()),
                    (*self.suppressed.borrow()).unwrap_or(suppression.checked),
                )
            }),
        }
    }

    fn notice(&self) -> bool {
        self.alert.notice
    }

    fn press_index(&self, index: usize) -> bool {
        let Some(button) = self.alert.buttons.get(index) else {
            return false;
        };
        let outcome = AlertOutcome {
            action: button.action.clone(),
            suppressed: self
                .suppressed
                .borrow()
                .filter(|_| self.alert.suppression.is_some()),
        };
        self.send(Some(outcome));
        true
    }

    fn press_key(&self, key: Key) -> bool {
        let Some(index) = self
            .alert
            .buttons
            .iter()
            .position(|button| button.key == key)
        else {
            return false;
        };
        self.press_index(index)
    }

    fn press_default(&self) -> bool {
        let Some(index) = self.alert.buttons.iter().position(|button| button.default) else {
            return false;
        };
        self.press_index(index)
    }

    fn dismiss(&self) {
        self.send(None);
    }

    fn toggle_suppression(&self) {
        if let Some(checked) = self.suppressed.borrow_mut().as_mut() {
            *checked = !*checked;
        }
    }

    fn capture_focus(&self, focus: Option<FocusHandle>) {
        if !self.focus_captured.replace(true) {
            *self.return_focus.borrow_mut() = focus;
        }
    }

    fn return_focus(&self) -> Option<FocusHandle> {
        self.return_focus.borrow().clone()
    }

    fn focus_captured(&self) -> bool {
        self.focus_captured.get()
    }

    fn focus_taken(&self) -> bool {
        self.focus_taken.get()
    }

    fn mark_focus_taken(&self) {
        self.focus_taken.set(true);
    }
}

#[derive(Default)]
struct AlertRegistry {
    states: BTreeMap<ModalId, Rc<dyn AlertState>>,
    owners: BTreeMap<u64, ModalId>,
    pending: BTreeMap<u64, VecDeque<ModalId>>,
}

impl AlertRegistry {
    fn active(&self, owner: &WindowRef) -> Option<ModalId> {
        self.owners.get(&owner.key()).copied()
    }

    fn state(&self, id: ModalId) -> Option<Rc<dyn AlertState>> {
        self.states.get(&id).cloned()
    }

    fn state_in_window(
        &self,
        window: AnyWindowHandle,
        cx: &App,
    ) -> Option<(ModalId, Rc<dyn AlertState>)> {
        self.owners
            .iter()
            .filter(|(owner, _)| owner_window(**owner, cx) == Some(window))
            .find_map(|(_, id)| Some((*id, self.state(*id)?)))
    }

    fn owner_has_alerts(&self, owner: &WindowRef) -> bool {
        let key = owner.key();
        self.owners.contains_key(&key)
            || self
                .pending
                .get(&key)
                .is_some_and(|pending| !pending.is_empty())
    }

    fn insert(&mut self, id: ModalId, state: Rc<dyn AlertState>, slot_busy: bool) -> bool {
        let owner = state.owner_key();
        let queued = slot_busy || self.owners.contains_key(&owner);
        if queued {
            self.pending.entry(owner).or_default().push_back(id);
        } else {
            self.owners.insert(owner, id);
        }
        self.states.insert(id, state);
        queued
    }

    fn remove(&mut self, id: ModalId) -> Option<(u64, Rc<dyn AlertState>)> {
        let state = self.states.remove(&id)?;
        let owner = state.owner_key();
        if self.owners.get(&owner) == Some(&id) {
            self.owners.remove(&owner);
        }
        if let Some(pending) = self.pending.get_mut(&owner) {
            pending.retain(|pending| *pending != id);
            if pending.is_empty() {
                self.pending.remove(&owner);
            }
        }
        Some((owner, state))
    }

    fn pop_pending(&mut self, owner: u64) -> Option<ModalId> {
        let id = self.pending.get_mut(&owner)?.pop_front()?;
        if self.pending.get(&owner).is_some_and(VecDeque::is_empty) {
            self.pending.remove(&owner);
        }
        if self.states.contains_key(&id) {
            self.owners.insert(owner, id);
            Some(id)
        } else {
            None
        }
    }
}

fn presenter_content(presenter: &Entity<AlertPresenter>) -> ModalContentFactory {
    let presenter = presenter.downgrade();
    Rc::new(move || {
        presenter.upgrade().map_or_else(
            || div().into_any_element(),
            |presenter| div().size_full().child(presenter).into_any_element(),
        )
    })
}

/// The window an alert's owner lives in. The app files an alert under its
/// editor (`Controller::shell_window_id`), other callers under the window.
fn owner_window(owner: u64, cx: &App) -> Option<AnyWindowHandle> {
    crate::entry::editor_windows(cx)
        .into_iter()
        .find(|(editor, _)| editor.entity_id().as_u64() == owner)
        .map(|(_, window)| window)
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find(|handle| handle.window_id().as_u64() == owner)
        })
}

fn owner_is_front(owner: &WindowRef, cx: &App) -> bool {
    owner_window(owner.key(), cx).is_some_and(|handle| cx.active_window() == Some(handle))
}

fn lane_escape<A: Clone>(alert: &Alert<A>) -> Option<AlertOutcome<A>> {
    let escape = keyed(&alert.buttons)
        .into_iter()
        .find(|button| button.key == Key::Escape);
    escape.map(|button| AlertOutcome {
        action: button.action.clone(),
        suppressed: alert.suppression.as_ref().map(|s| s.checked),
    })
}

fn refresh_owner(owner: u64, cx: &mut App) {
    let Some(target) = owner_window(owner, cx) else {
        return;
    };
    cx.defer(move |cx| {
        let _ = target.update(cx, |_, window, _| window.refresh());
    });
}

fn restore_focus(owner: u64, focus: Option<FocusHandle>, cx: &mut App) {
    let Some(focus) = focus else { return };
    let Some(target) = owner_window(owner, cx) else {
        return;
    };
    cx.defer(move |cx| {
        let _ = target.update(cx, |_, window, cx| focus.focus(window, cx));
    });
}

fn restore_present_refresh_detached(
    app: AsyncApp,
    owner: u64,
    focus: Option<FocusHandle>,
    mut modal: EmbeddedModalHost,
    registry: Rc<RefCell<AlertRegistry>>,
    presenter: WeakEntity<AlertPresenter>,
) {
    let executor = app.foreground_executor().clone();
    executor
        .spawn(async move {
            app.update(move |cx| {
                restore_focus(owner, focus, cx);
                if let Some(presenter) = presenter.upgrade() {
                    let next = registry.borrow_mut().pop_pending(owner);
                    if let Some(next) = next {
                        let content = presenter_content(&presenter);
                        modal.present(next, content, cx);
                        presenter.update(cx, |_, cx| cx.notify());
                    }
                }
                refresh_owner(owner, cx);
            });
        })
        .detach();
}

/// Linux implementation of the portable alert seam over the embedded modal
/// slot introduced for GPUI sheets.
pub(crate) struct LinuxAlertHost {
    modal: EmbeddedModalHost,
    registry: Rc<RefCell<AlertRegistry>>,
    presenter: Entity<AlertPresenter>,
    app: AsyncApp,
}

impl LinuxAlertHost {
    pub(crate) fn new(modal: EmbeddedModalHost, tokens: pm_design::Tokens, cx: &mut App) -> Self {
        #[cfg(not(test))]
        cx.set_prompt_builder(prompt_renderer);
        let registry = Rc::new(RefCell::new(AlertRegistry::default()));
        let presenter =
            cx.new(|cx| AlertPresenter::new(registry.clone(), modal.clone(), tokens, cx));
        let cleared = modal.cleared_events();
        let mut listener_modal = modal.clone();
        let listener_registry = registry.clone();
        let listener_presenter = presenter.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(owner) = cleared.recv().await {
                if listener_modal.active(&owner).is_some() {
                    continue;
                }
                let next = listener_registry.borrow_mut().pop_pending(owner.key());
                let Some(next) = next else { continue };
                let Some(presenter) = listener_presenter.upgrade() else {
                    break;
                };
                cx.update(|cx| {
                    let content = presenter_content(&presenter);
                    listener_modal.present(next, content, cx);
                    presenter.update(cx, |_, cx| cx.notify());
                    refresh_owner(owner.key(), cx);
                });
            }
        })
        .detach();
        Self {
            modal,
            registry,
            presenter,
            app: cx.to_async(),
        }
    }

    fn present(&mut self, id: ModalId, cx: &mut App) {
        let owner = self
            .registry
            .borrow()
            .state(id)
            .map(|state| state.owner_key());
        let content = presenter_content(&self.presenter);
        self.modal.present(id, content, cx);
        self.presenter.update(cx, |_, cx| cx.notify());
        if let Some(owner) = owner {
            refresh_owner(owner, cx);
        }
    }

    fn present_next(&mut self, owner: u64, cx: &mut App) {
        let next = self.registry.borrow_mut().pop_pending(owner);
        if let Some(next) = next {
            self.present(next, cx);
        }
    }

    fn remove_and_present(&mut self, id: ModalId, cx: &mut App) {
        let Some((owner, state)) = self.registry.borrow_mut().remove(id) else {
            return;
        };
        self.modal.dismiss_alert_now(id);
        restore_focus(owner, state.return_focus(), cx);
        self.present_next(owner, cx);
        self.presenter.update(cx, |_, cx| cx.notify());
        refresh_owner(owner, cx);
    }

    fn finish(
        &mut self,
        id: ModalId,
        press: impl FnOnce(&dyn AlertState) -> bool,
        cx: &mut App,
    ) -> bool {
        let Some(state) = self.registry.borrow().state(id) else {
            return false;
        };
        if !press(&*state) {
            return false;
        }
        self.remove_and_present(id, cx);
        true
    }

    /// Directly activate the default answer. Menu commands and tests use this
    /// same path as the rendered Return key; no input event is synthesized.
    pub(crate) fn press_default(&mut self, owner: &WindowRef, cx: &mut App) -> bool {
        let Some(id) = self.registry.borrow().active(owner) else {
            return false;
        };
        self.finish(id, |state| state.press_default(), cx)
    }

    /// Directly activate the Escape answer, using the same keyed-button rules
    /// as the rendered Escape key.
    pub(crate) fn press_escape(&mut self, owner: &WindowRef, cx: &mut App) -> bool {
        let Some(id) = self.registry.borrow().active(owner) else {
            return false;
        };
        self.finish(id, |state| state.press_key(Key::Escape), cx)
    }

    /// Directly activate a button by its logical blueprint order.
    pub(crate) fn press_button(&mut self, owner: &WindowRef, index: usize, cx: &mut App) -> bool {
        let Some(id) = self.registry.borrow().active(owner) else {
            return false;
        };
        self.finish(id, |state| state.press_index(index), cx)
    }

    /// Dismiss the active alert without choosing an answer.
    pub(crate) fn dismiss_active(&mut self, owner: &WindowRef, cx: &mut App) -> bool {
        let Some(id) = self.registry.borrow().active(owner) else {
            return false;
        };
        let Some(state) = self.registry.borrow().state(id) else {
            return false;
        };
        state.dismiss();
        self.remove_and_present(id, cx);
        true
    }

    pub(crate) fn toggle_suppression(&mut self, owner: &WindowRef, cx: &mut App) -> bool {
        let Some(id) = self.registry.borrow().active(owner) else {
            return false;
        };
        let Some(state) = self.registry.borrow().state(id) else {
            return false;
        };
        state.toggle_suppression();
        self.presenter.update(cx, |_, cx| cx.notify());
        true
    }

    #[cfg(test)]
    pub(crate) fn presenter(&self) -> Entity<AlertPresenter> {
        self.presenter.clone()
    }
}

impl AlertHost for LinuxAlertHost {
    fn show<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        cx: &mut gpui::App,
    ) -> AlertHandle<A> {
        let modal = self.modal.reserve(ModalPlacement::Sheet(owner.clone()));
        let (tx, rx) = async_channel::bounded(1);
        let state = Rc::new(AlertStateImpl::new(owner.clone(), alert, tx));
        let slot_busy = self.modal.active(owner).is_some();
        let queued = self.registry.borrow_mut().insert(modal, state, slot_busy);
        if !queued {
            self.present(modal, cx);
        }
        AlertHandle { modal, answer: rx }
    }

    fn show_when_front<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        cx: &mut gpui::App,
    ) -> AlertHandle<A> {
        if crate::platform::lane_launch() && cx.active_window().is_none() {
            let modal = self.modal.reserve(ModalPlacement::Sheet(owner.clone()));
            let (tx, rx) = async_channel::bounded(1);
            let _ = tx.try_send(lane_escape(&alert));
            self.modal.dismiss_alert_now(modal);
            eprintln!("powermove: a question in the background answered itself (lane launch)");
            return AlertHandle { modal, answer: rx };
        }
        if owner_is_front(owner, cx)
            && self.modal.active(owner).is_none()
            && self.registry.borrow().active(owner).is_none()
        {
            return self.show(owner, alert, cx);
        }

        let modal = self.modal.reserve(ModalPlacement::Sheet(owner.clone()));
        let (tx, rx) = async_channel::bounded(1);
        let cancel = tx.clone();
        let state = Rc::new(AlertStateImpl::new(owner.clone(), alert, tx));
        let owner = owner.clone();
        let mut modal_host = self.modal.clone();
        let registry = self.registry.clone();
        let presenter = self.presenter.downgrade();
        cx.spawn(async move |cx| {
            let mut presented = false;
            while !cancel.is_closed() {
                let (exists, front) = cx.update(|cx| {
                    (
                        owner_window(owner.key(), cx).is_some(),
                        owner_is_front(&owner, cx),
                    )
                });
                if !exists {
                    break;
                }
                if front && modal_host.active(&owner).is_none() {
                    let Some(presenter) = presenter.upgrade() else {
                        break;
                    };
                    cx.update(|cx| {
                        let slot_busy = modal_host.active(&owner).is_some();
                        let alert_state: Rc<dyn AlertState> = state.clone();
                        let queued = registry.borrow_mut().insert(modal, alert_state, slot_busy);
                        if !queued {
                            let content = presenter_content(&presenter);
                            modal_host.present(modal, content, cx);
                            presenter.update(cx, |_, cx| cx.notify());
                            refresh_owner(owner.key(), cx);
                        }
                    });
                    presented = true;
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
            if !presented {
                cx.update(|_cx| modal_host.dismiss_alert_now(modal));
            }
        })
        .detach();
        AlertHandle { modal, answer: rx }
    }

    fn dismiss_notices(&mut self, owner: &WindowRef) -> bool {
        loop {
            let owner_key = owner.key();
            let (active_notice, pending_notices) = {
                let registry = self.registry.borrow();
                let active_notice = registry
                    .owners
                    .get(&owner_key)
                    .and_then(|id| registry.state(*id))
                    .filter(|state| state.notice())
                    .map(|state| (registry.active(owner).expect("active"), state));
                let pending_notices = registry
                    .pending
                    .get(&owner_key)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| {
                        registry
                            .state(*id)
                            .filter(|state| state.notice())
                            .map(|state| (*id, state))
                    })
                    .collect::<Vec<_>>();
                (active_notice, pending_notices)
            };
            if active_notice.is_none() && pending_notices.is_empty() {
                break;
            }
            for (id, state) in pending_notices {
                state.dismiss();
                self.registry.borrow_mut().remove(id);
            }
            if let Some((id, state)) = active_notice {
                state.dismiss();
                let removed = self.registry.borrow_mut().remove(id);
                self.modal.dismiss_alert_now(id);
                if let Some((owner, state)) = removed {
                    restore_present_refresh_detached(
                        self.app.clone(),
                        owner,
                        state.return_focus(),
                        self.modal.clone(),
                        self.registry.clone(),
                        self.presenter.downgrade(),
                    );
                }
            }
        }
        self.free_of_sheets(owner)
    }

    fn free_of_sheets(&self, owner: &WindowRef) -> bool {
        self.modal.active(owner).is_none() && !self.registry.borrow().owner_has_alerts(owner)
    }
}

pub(crate) struct AlertPresenter {
    registry: Rc<RefCell<AlertRegistry>>,
    modal: EmbeddedModalHost,
    tokens: pm_design::Tokens,
    motion: Motion<u64>,
    focus_handles: BTreeMap<String, FocusHandle>,
    focus_order: Vec<(String, FocusHandle)>,
}

impl AlertPresenter {
    fn new(
        registry: Rc<RefCell<AlertRegistry>>,
        modal: EmbeddedModalHost,
        tokens: pm_design::Tokens,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            registry,
            modal,
            tokens,
            motion: Motion::default(),
            focus_handles: BTreeMap::new(),
            focus_order: Vec::new(),
        }
    }

    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn control_focus(&mut self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus_handles
            .entry(id.into())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn register_focus(&mut self, id: &str, focus: FocusHandle) {
        if !self.focus_order.iter().any(|(seen, _)| seen == id) {
            self.focus_order.push((id.into(), focus));
        }
    }

    fn focus_tab(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_order.is_empty() {
            return;
        }
        let current = self
            .focus_order
            .iter()
            .position(|(_, focus)| focus.contains_focused(window, cx));
        let len = self.focus_order.len();
        let index = current.map_or(if reverse { len - 1 } else { 0 }, |index| {
            if reverse {
                (index + len - 1) % len
            } else {
                (index + 1) % len
            }
        });
        window.note_keyboard_input();
        window.focus(&self.focus_order[index].1, cx);
        cx.notify();
    }

    fn present_next(&mut self, owner: u64, cx: &mut Context<Self>) {
        let next = self.registry.borrow_mut().pop_pending(owner);
        if let Some(next) = next {
            let content = presenter_content(&cx.entity());
            self.modal.present(next, content, cx);
        }
    }

    fn remove_and_present(&mut self, id: ModalId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((owner, state)) = self.registry.borrow_mut().remove(id) else {
            return;
        };
        self.modal.dismiss_alert_now(id);
        if let Some(focus) = state.return_focus() {
            window.focus(&focus, cx);
        }
        self.present_next(owner, cx);
        cx.notify();
    }

    fn finish(
        &mut self,
        id: ModalId,
        press: impl FnOnce(&dyn AlertState) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.registry.borrow().state(id) else {
            return;
        };
        if press(&*state) {
            self.remove_and_present(id, window, cx);
        }
    }

    fn button(
        &self,
        kit: &Kit,
        id: ModalId,
        index: usize,
        button: &ButtonVisual,
        focus: Option<&FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let kind = if button.default {
            KitButton::Primary
        } else if button.destructive {
            KitButton::Destructive
        } else {
            KitButton::Neutral
        };
        let (ring, ring_w, _) = kit.t.focus_ring();
        kit.button(
            format!("alert-button-{}-{index}", id.0),
            button.label.clone(),
            kind,
            None,
            None,
        )
        .debug_selector(|| format!("alert-button-{}-{index}", id.0))
        .min_w(px(76.))
        .cursor_pointer()
        .when_some(focus, |btn, focus| btn.track_focus(focus))
        .focus_visible_style(move |style| style.border(px(ring_w)).border_color(rgb(ring)))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                view.finish(id, |state| state.press_index(index), window, cx);
            }
        }))
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            view.finish(id, |state| state.press_index(index), window, cx);
        }))
    }
}

impl Render for AlertPresenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The appearance may have changed since the window opened.
        self.tokens = pm_shell::scale().clone();
        self.motion.frame(window);
        let shown = self
            .registry
            .borrow()
            .state_in_window(window.window_handle(), cx);
        let Some((id, state)) = shown else {
            self.focus_handles.clear();
            self.focus_order.clear();
            return div().into_any_element();
        };
        if !state.focus_captured() {
            let alert_has_focus = self
                .focus_handles
                .values()
                .any(|focus| focus.contains_focused(window, cx));
            state.capture_focus(if alert_has_focus {
                None
            } else {
                window.focused(cx)
            });
        }
        let visual = state.visual();
        self.focus_order.clear();
        let mut focuses = Vec::new();
        for (index, _) in visual.buttons.iter().enumerate() {
            let key = format!("button-{id:?}-{index}");
            let focus = self.control_focus(&key, cx);
            self.register_focus(&key, focus.clone());
            focuses.push(focus);
        }
        let suppression_focus = visual.suppression.as_ref().map(|_| {
            let key = format!("suppression-{id:?}");
            let focus = self.control_focus(&key, cx);
            self.register_focus(&key, focus.clone());
            focus
        });
        if !state.focus_taken() {
            let focus = visual
                .buttons
                .iter()
                .position(|button| button.default)
                .and_then(|index| focuses.get(index))
                .or(focuses.first())
                .or(suppression_focus.as_ref());
            if let Some(focus) = focus {
                window.focus(focus, cx);
                state.mark_focus_taken();
            }
        }

        let tokens = self.tokens.clone();
        let kit = Kit::new(&tokens, &self.motion, Self::motion, window, cx);
        let outer_radius = tokens.radius.xl;
        let suppression = visual.suppression.clone().map(|(label, checked)| {
            div()
                .id(format!("alert-suppression-{}", id.0))
                .debug_selector(|| format!("alert-suppression-{}", id.0))
                .role(Role::CheckBox)
                .aria_label(label.clone())
                .flex()
                .items_center()
                .gap(px(tokens.space.md))
                .cursor_pointer()
                .when_some(suppression_focus.as_ref(), |row, focus| {
                    row.track_focus(focus)
                })
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(state) = view.registry.borrow().state(id) {
                        state.toggle_suppression();
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(16.))
                        .rounded(px(tokens.radius.xs))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(checked, |d| {
                            let mark = tokens.colors.selected_text;
                            d.bg(rgb(tokens.colors.accent)).child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        let w = f32::from(bounds.size.width);
                                        let h = f32::from(bounds.size.height);
                                        let at = |x: f32, y: f32| {
                                            bounds.origin + point(px(x * w), px(y * h))
                                        };
                                        let mut path = PathBuilder::stroke(px(1.6));
                                        path.move_to(at(0.22, 0.52));
                                        path.line_to(at(0.42, 0.74));
                                        path.line_to(at(0.78, 0.28));
                                        if let Ok(built) = path.build() {
                                            window.paint_path(built, rgb(mark));
                                        }
                                    },
                                )
                                .size_full(),
                            )
                        })
                        .when(!checked, |d| {
                            d.bg(rgb(tokens.colors.field))
                                .shadow(pm_shell::kit::well_edge(&tokens))
                        }),
                )
                .child(
                    div()
                        .text_role(&tokens, Text::Body)
                        .text_color(rgb(tokens.colors.text))
                        .child(label),
                )
                .into_any_element()
        });
        // Render secondary buttons left-to-right (reversed from macOS logical
        // order) and always place the default button at the far right.
        let mut display_order: Vec<usize> = visual
            .buttons
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.default)
            .map(|(i, _)| i)
            .rev()
            .collect();
        display_order.extend(
            visual
                .buttons
                .iter()
                .enumerate()
                .filter(|(_, b)| b.default)
                .map(|(i, _)| i),
        );
        let buttons = display_order
            .into_iter()
            .map(|index| {
                self.button(&kit, id, index, &visual.buttons[index], focuses.get(index), cx)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let viewport_h = f32::from(window.viewport_size().height);
        let top_offset = if viewport_h > 0. {
            (viewport_h * 0.18).clamp(88., 180.)
        } else {
            112.
        };
        let registry_id = id;
        div()
            .id("linux-alert-layer")
            .size_full()
            .occlude()
            .bg(hsla(0., 0., 0., 0.48))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(top_offset))
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .id("linux-alert")
                    .debug_selector(|| "linux-alert".into())
                    .role(Role::AlertDialog)
                    .aria_label(visual.message.clone())
                    .w(px(420.))
                    .max_w(relative(0.9))
                    .p(px(tokens.metrics.sheet_inset))
                    .corner(&tokens, outer_radius)
                    .bg(rgb(tokens.colors.floating))
                    .text_color(rgb(tokens.colors.text))
                    .text_role(&tokens, Text::Reading)
                    .font_family(pm_design::TEXT_FONT)
                    .elevated(&tokens, Elevation::Sheet)
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        if key == "tab" {
                            cx.stop_propagation();
                            view.focus_tab(event.keystroke.modifiers.shift, window, cx);
                            return;
                        }
                        if key == "enter" {
                            cx.stop_propagation();
                            view.finish(registry_id, |state| state.press_default(), window, cx);
                        } else if key == "escape" {
                            cx.stop_propagation();
                            view.finish(
                                registry_id,
                                |state| state.press_key(Key::Escape),
                                window,
                                cx,
                            );
                        } else if key == "d" && event.keystroke.modifiers.secondary() {
                            cx.stop_propagation();
                            view.finish(
                                registry_id,
                                |state| state.press_key(Key::CommandD),
                                window,
                                cx,
                            );
                        }
                    }))
                    .child(
                        div()
                            .text_role(&tokens, Text::Heading)
                            .text_color(rgb(if visual.critical {
                                tokens.colors.danger
                            } else {
                                tokens.colors.text
                            }))
                            .child(visual.message.clone()),
                    )
                    .when(!visual.informative.is_empty(), |dialog| {
                        dialog.child(
                            div()
                                .mt(px(tokens.space.md))
                                .text_role(&tokens, Text::Reading)
                                .text_color(rgb(tokens.colors.secondary))
                                .child(visual.informative.clone()),
                        )
                    })
                    .when_some(suppression, |dialog, suppression| {
                        dialog.child(div().mt(px(tokens.space.lg)).child(suppression))
                    })
                    .child(
                        div()
                            .mt(px(tokens.space.xl))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(tokens.space.md))
                            .children(buttons),
                    ),
            )
            .child(kit.settle())
            .into_any_element()
    }
}

#[cfg(not(test))]
struct LinuxPromptRenderer {
    critical: bool,
    message: String,
    detail: Option<String>,
    actions: Vec<(String, bool)>,
    action_focus: Vec<FocusHandle>,
    focus: FocusHandle,
    motion: Motion<u64>,
}

#[cfg(not(test))]
impl LinuxPromptRenderer {
    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn display_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (1..self.actions.len()).collect();
        if !self.actions.is_empty() {
            order.push(0);
        }
        order
    }

    fn cycle_focus(&self, backwards: bool, window: &mut Window, cx: &mut App) {
        let order = self.display_order();
        if order.is_empty() {
            return;
        }
        let current = window.focused(cx).and_then(|focused| {
            order
                .iter()
                .position(|&ix| self.action_focus[ix] == focused)
        });
        let next = match (current, backwards) {
            (Some(pos), true) => pos.checked_sub(1).unwrap_or(order.len() - 1),
            (Some(pos), false) => (pos + 1) % order.len(),
            (None, true) => order.len() - 1,
            (None, false) => 0,
        };
        window.focus(&self.action_focus[order[next]], cx);
    }

    fn cancel_index(&self) -> Option<usize> {
        self.actions
            .iter()
            .position(|(_, cancel)| *cancel)
            .or_else(|| {
                self.actions
                    .iter()
                    .position(|(label, _)| label.eq_ignore_ascii_case("cancel"))
            })
    }
}

#[cfg(not(test))]
impl EventEmitter<PromptResponse> for LinuxPromptRenderer {}

#[cfg(not(test))]
impl Focusable for LinuxPromptRenderer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(not(test))]
impl Render for LinuxPromptRenderer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = pm_shell::scale().clone();
        self.motion.frame(window);
        let kit = Kit::new(&tokens, &self.motion, Self::motion, window, cx);
        let (ring, ring_w, _) = kit.t.focus_ring();
        let display_order = self.display_order();
        let buttons = display_order
            .into_iter()
            .map(|ix| {
                let (ref label, _) = self.actions[ix];
                let kind = if ix == 0 {
                    KitButton::Primary
                } else {
                    KitButton::Neutral
                };
                kit.button(
                    format!("linux-prompt-button-{ix}"),
                    label.clone(),
                    kind,
                    None,
                    None,
                )
                .min_w(px(76.))
                .cursor_pointer()
                .track_focus(&self.action_focus[ix])
                .focus_visible_style(move |style| style.border(px(ring_w)).border_color(rgb(ring)))
                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.emit(PromptResponse(ix));
                        cx.stop_propagation();
                    }
                }))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PromptResponse(ix));
                    cx.stop_propagation();
                }))
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let viewport_h = f32::from(window.viewport_size().height);
        let top_offset = if viewport_h > 0. {
            (viewport_h * 0.18).clamp(88., 180.)
        } else {
            112.
        };
        div()
            .id("linux-prompt-layer")
            .size_full()
            .occlude()
            .bg(hsla(0., 0., 0., 0.48))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(top_offset))
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .id("linux-prompt")
                    .role(Role::AlertDialog)
                    .aria_label(self.message.clone())
                    .track_focus(&self.focus)
                    .w(px(420.))
                    .max_w(relative(0.9))
                    .p(px(tokens.metrics.sheet_inset))
                    .corner(&tokens, tokens.radius.xl)
                    .bg(rgb(tokens.colors.floating))
                    .text_color(rgb(tokens.colors.text))
                    .text_role(&tokens, Text::Reading)
                    .font_family(pm_design::TEXT_FONT)
                    .elevated(&tokens, Elevation::Sheet)
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "tab" => {
                                cx.stop_propagation();
                                view.cycle_focus(event.keystroke.modifiers.shift, window, cx);
                            }
                            "enter" => {
                                cx.stop_propagation();
                                if !view.actions.is_empty() {
                                    cx.emit(PromptResponse(0));
                                }
                            }
                            "escape" => {
                                if let Some(ix) = view.cancel_index() {
                                    cx.stop_propagation();
                                    cx.emit(PromptResponse(ix));
                                }
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        div()
                            .text_role(&tokens, Text::Heading)
                            .text_color(rgb(if self.critical {
                                tokens.colors.danger
                            } else {
                                tokens.colors.text
                            }))
                            .child(self.message.clone()),
                    )
                    .when_some(self.detail.clone(), |dialog, detail| {
                        dialog.child(
                            div()
                                .mt(px(tokens.space.md))
                                .text_role(&tokens, Text::Reading)
                                .text_color(rgb(tokens.colors.secondary))
                                .child(detail),
                        )
                    })
                    .child(
                        div()
                            .mt(px(tokens.space.xl))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(tokens.space.md))
                            .children(buttons),
                    ),
            )
            .child(kit.settle())
            .into_any_element()
    }
}

#[cfg(not(test))]
fn prompt_renderer(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let view = cx.new(|cx| LinuxPromptRenderer {
        critical: level == PromptLevel::Critical,
        message: linux_copy(message),
        detail: detail.map(linux_copy),
        actions: actions
            .iter()
            .map(|action| (linux_copy(action.label().as_ref()), action.is_cancel()))
            .collect(),
        action_focus: actions
            .iter()
            .map(|_| cx.focus_handle().tab_stop(true))
            .collect(),
        focus: cx.focus_handle(),
        motion: Motion::default(),
    });
    let default_focus = view.read(cx).action_focus.first().cloned();
    let handle = handle.with_view(view, window, cx);
    if let Some(focus) = default_focus {
        window.focus(&focus, cx);
    }
    handle
}

#[cfg(test)]
mod tests {
    use super::{AlertPresenter, LinuxAlertHost};
    use crate::linux::sheet::LinuxSheetHost;
    use crate::seams::alert::{Alert, AlertHost, Button};
    use crate::seams::modal::{ModalHost, ModalPlacement};
    use crate::seams::sheet::SheetHost;
    use crate::seams::window::WindowRef;
    use crate::surfaces::new_project;
    use gpui::prelude::FluentBuilder;
    use gpui::{
        App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
        ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window, div, px, size,
    };

    fn run_alert_test(name: &'static str, test: fn(&mut TestAppContext)) {
        gpui::run_test(
            1,
            &[],
            0,
            &mut |dispatcher, _seed| {
                let mut cx = gpui::TestAppContext::build(dispatcher.clone(), Some(name));
                let entity_refcounts = cx.app.borrow().ref_counts_drop_handle();
                test(&mut cx);
                drop(entity_refcounts);
                cx.run_until_parked();
                cx.update(|cx| {
                    cx.background_executor().forbid_parking();
                    cx.quit();
                });
                cx.run_until_parked();
                drop(cx);
                dispatcher.drain_tasks();
                drop(dispatcher);
            },
            None,
        );
    }

    fn host(cx: &mut App) -> (LinuxSheetHost, LinuxAlertHost) {
        let sheets = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
        let alerts = LinuxAlertHost::new(sheets.modal(), pm_shell::scale().clone(), cx);
        (sheets, alerts)
    }

    fn alert() -> Alert<&'static str> {
        Alert::new(
            "Move “Launch Film” to Trash?",
            "You can restore this project from Trash.",
            vec![
                Button::new("Move to Trash", "trash").default(),
                Button::new("Cancel", "cancel").cancel(),
            ],
        )
    }

    fn alert_default_cancel_destructive_and_dismissal_are_directly_dispatched_impl(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let (_sheets, mut host) = host(cx);
            let owner = WindowRef::new(31);

            let first = host.show(&owner, alert(), cx);
            assert!(!host.free_of_sheets(&owner));
            assert!(host.press_default(&owner, cx));
            assert_eq!(
                first.answer.try_recv().unwrap().map(|o| o.action),
                Some("trash")
            );
            assert!(host.free_of_sheets(&owner));

            let second = host.show(&owner, alert(), cx);
            assert!(host.press_escape(&owner, cx));
            assert_eq!(
                second.answer.try_recv().unwrap().map(|o| o.action),
                Some("cancel")
            );

            let destructive_alert = Alert::new(
                "Delete forever?",
                "This cannot be undone from Home.",
                vec![
                    Button::new("Cancel", "cancel").default().cancel(),
                    Button::new("Delete Forever", "delete").destructive(),
                ],
            );
            let third = host.show(&owner, destructive_alert, cx);
            assert!(host.press_button(&owner, 1, cx));
            assert_eq!(
                third.answer.try_recv().unwrap().map(|o| o.action),
                Some("delete")
            );

            let fourth = host.show(&owner, alert(), cx);
            assert!(host.dismiss_active(&owner, cx));
            assert_eq!(fourth.answer.try_recv().unwrap(), None);
            assert!(host.free_of_sheets(&owner));
        });
    }

    #[test]
    fn alert_default_cancel_destructive_and_dismissal_are_directly_dispatched() {
        run_alert_test(
            "alert_default_cancel_destructive_and_dismissal_are_directly_dispatched",
            alert_default_cancel_destructive_and_dismissal_are_directly_dispatched_impl,
        );
    }

    fn free_of_sheets_includes_an_embedded_sheet_not_only_alerts_impl(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (sheets, host) = host(cx);
            let owner = WindowRef::new(34);
            let mut modal = sheets.modal();
            let id = modal.reserve(ModalPlacement::Sheet(owner.clone()));
            modal.present(id, std::rc::Rc::new(|| div().into_any_element()), cx);
            assert!(!host.free_of_sheets(&owner));
            modal.dismiss(id, cx);
            assert!(host.free_of_sheets(&owner));
        });
    }

    #[test]
    fn free_of_sheets_includes_an_embedded_sheet_not_only_alerts() {
        run_alert_test(
            "free_of_sheets_includes_an_embedded_sheet_not_only_alerts",
            free_of_sheets_includes_an_embedded_sheet_not_only_alerts_impl,
        );
    }

    fn notice_dismissal_reports_whether_the_owner_is_free_of_sheets_impl(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (_sheets, mut host) = host(cx);
            let owner = WindowRef::new(32);
            let notice = host.show(&owner, alert().notice(), cx);
            assert!(!host.free_of_sheets(&owner));
            assert!(host.dismiss_notices(&owner));
            assert_eq!(notice.answer.try_recv().unwrap(), None);
            assert!(host.free_of_sheets(&owner));

            let question = host.show(&owner, alert(), cx);
            assert!(!host.dismiss_notices(&owner));
            assert!(question.answer.try_recv().is_err());
            assert!(host.press_escape(&owner, cx));
            assert!(host.free_of_sheets(&owner));
        });
    }

    #[test]
    fn notice_dismissal_reports_whether_the_owner_is_free_of_sheets() {
        run_alert_test(
            "notice_dismissal_reports_whether_the_owner_is_free_of_sheets",
            notice_dismissal_reports_whether_the_owner_is_free_of_sheets_impl,
        );
    }

    fn suppression_state_is_committed_with_the_answer_impl(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (_sheets, mut host) = host(cx);
            let owner = WindowRef::new(33);
            let handle = host.show(
                &owner,
                alert().suppression("Download automatically", false),
                cx,
            );
            assert!(host.toggle_suppression(&owner, cx));
            assert!(host.press_default(&owner, cx));
            let outcome = handle.answer.try_recv().unwrap().unwrap();
            assert_eq!(outcome.action, "trash");
            assert_eq!(outcome.suppressed, Some(true));
        });
    }

    #[test]
    fn suppression_state_is_committed_with_the_answer() {
        run_alert_test(
            "suppression_state_is_committed_with_the_answer",
            suppression_state_is_committed_with_the_answer_impl,
        );
    }

    struct SlotRoot {
        sheets: LinuxSheetHost,
        frames: std::rc::Rc<std::cell::Cell<usize>>,
        modal_seen: std::rc::Rc<std::cell::Cell<bool>>,
    }

    impl Render for SlotRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let modal = self.sheets.modal_element();
            self.frames.set(self.frames.get() + 1);
            self.modal_seen.set(modal.is_some());
            div()
                .size_full()
                .relative()
                .when_some(modal, |root, modal| root.child(modal))
        }
    }

    struct PriorFocus {
        focus: FocusHandle,
    }

    impl Render for PriorFocus {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().track_focus(&self.focus)
        }
    }

    struct PriorRoot {
        prior: Entity<PriorFocus>,
        presenter: Entity<AlertPresenter>,
    }

    impl Render for PriorRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(self.prior.clone())
                .child(self.presenter.clone())
        }
    }

    fn repaint(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    fn focus_fixture(
        cx: &mut TestAppContext,
    ) -> (LinuxAlertHost, FocusHandle, VisualTestContext, WindowRef) {
        cx.executor().allow_parking();
        let host = cx.update(|cx| {
            let sheets = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            LinuxAlertHost::new(sheets.modal(), pm_shell::scale().clone(), cx)
        });
        let presenter = host.presenter();
        let prior = cx.new(|cx| PriorFocus {
            focus: cx.focus_handle().tab_stop(true),
        });
        let root_prior = prior.clone();
        let root_presenter = presenter.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| PriorRoot {
            prior: root_prior,
            presenter: root_presenter,
        });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        let prior_focus = prior.read_with(&vcx, |prior, _| prior.focus.clone());
        vcx.update(|window, cx| window.focus(&prior_focus, cx));
        let owner =
            vcx.update(|window, _| WindowRef::new(window.window_handle().window_id().as_u64()));
        (host, prior_focus, vcx, owner)
    }

    fn answering_restores_the_owner_focus_the_alert_captured_impl(cx: &mut TestAppContext) {
        let (mut host, prior_focus, mut vcx, owner) = focus_fixture(cx);
        let answer = cx.update(|cx| host.show(&owner, alert(), cx));
        repaint(&mut vcx);
        vcx.update(|window, _| {
            assert!(
                !prior_focus.is_focused(window),
                "the alert takes focus while it is open"
            );
        });

        assert!(cx.update(|cx| host.press_default(&owner, cx)));
        assert_eq!(
            answer
                .answer
                .try_recv()
                .unwrap()
                .map(|outcome| outcome.action),
            Some("trash")
        );
        repaint(&mut vcx);
        vcx.update(|window, _| {
            assert!(
                prior_focus.is_focused(window),
                "answering restores the focus the alert captured"
            );
        });
    }

    #[test]
    fn answering_restores_the_owner_focus_the_alert_captured() {
        run_alert_test(
            "answering_restores_the_owner_focus_the_alert_captured",
            answering_restores_the_owner_focus_the_alert_captured_impl,
        );
    }

    fn first_presentation_invalidates_the_owner_and_uses_the_modal_slot_impl(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (sheets, mut host) = cx.update(|cx| host(cx));
        let frames = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let modal_seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let root_frames = frames.clone();
        let root_modal_seen = modal_seen.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| SlotRoot {
            sheets,
            frames: root_frames,
            modal_seen: root_modal_seen,
        });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        let owner =
            vcx.update(|window, _| WindowRef::new(window.window_handle().window_id().as_u64()));
        let before = frames.get();
        assert!(!modal_seen.get());

        let answer = cx.update(|cx| host.show(&owner, alert(), cx));
        vcx.run_until_parked();

        assert!(
            frames.get() > before,
            "showing the first alert invalidates its owner window"
        );
        assert!(
            modal_seen.get(),
            "the invalidated frame reaches the C03 modal slot"
        );
        assert!(cx.update(|cx| host.press_escape(&owner, cx)));
        assert_eq!(
            answer
                .answer
                .try_recv()
                .unwrap()
                .map(|outcome| outcome.action),
            Some("cancel")
        );
    }

    #[test]
    fn first_presentation_invalidates_the_owner_and_uses_the_modal_slot() {
        run_alert_test(
            "first_presentation_invalidates_the_owner_and_uses_the_modal_slot",
            first_presentation_invalidates_the_owner_and_uses_the_modal_slot_impl,
        );
    }

    fn alerts_queue_behind_an_open_sheet_until_it_closes_impl(cx: &mut TestAppContext) {
        let (mut sheets, mut host) = cx.update(|cx| host(cx));
        let owner = WindowRef::new(35);
        let form = new_project::NewProjectForm::new(
            "owner".into(),
            None,
            &new_project::default_format(),
            &[],
        );
        let open = sheets
            .open_blueprint(&owner, new_project::blueprint(&form), Some("name"))
            .unwrap();
        let answer = cx.update(|cx| host.show(&owner, alert(), cx));

        assert_eq!(host.registry.borrow().active(&owner), None);
        let occupied = sheets.modal().active(&owner);
        assert!(occupied.is_some());
        assert_ne!(occupied, Some(answer.modal));

        sheets.close(open.id);
        cx.run_until_parked();

        assert_eq!(sheets.modal().active(&owner), Some(answer.modal));
        assert_eq!(host.registry.borrow().active(&owner), Some(answer.modal));
        assert!(cx.update(|cx| host.press_default(&owner, cx)));
        assert_eq!(
            answer
                .answer
                .try_recv()
                .unwrap()
                .map(|outcome| outcome.action),
            Some("trash")
        );
    }

    #[test]
    fn alerts_queue_behind_an_open_sheet_until_it_closes() {
        run_alert_test(
            "alerts_queue_behind_an_open_sheet_until_it_closes",
            alerts_queue_behind_an_open_sheet_until_it_closes_impl,
        );
    }

    fn notice_dismissal_does_not_pass_stale_focus_to_the_next_alert_impl(cx: &mut TestAppContext) {
        let (mut host, prior_focus, mut vcx, owner) = focus_fixture(cx);
        let notice = cx.update(|cx| host.show(&owner, alert().notice(), cx));
        let question = cx.update(|cx| host.show(&owner, alert(), cx));
        repaint(&mut vcx);

        assert!(!host.dismiss_notices(&owner));
        assert_eq!(notice.answer.try_recv().unwrap(), None);
        cx.run_until_parked();
        repaint(&mut vcx);
        vcx.update(|window, _| {
            assert!(
                !prior_focus.is_focused(window),
                "the queued question takes focus after the notice is dismissed"
            );
        });

        assert!(cx.update(|cx| host.press_default(&owner, cx)));
        assert_eq!(
            question
                .answer
                .try_recv()
                .unwrap()
                .map(|outcome| outcome.action),
            Some("trash")
        );
        repaint(&mut vcx);
        vcx.update(|window, _| {
            assert!(
                prior_focus.is_focused(window),
                "the queued question restores the owner's original focus, not the removed notice"
            );
        });
    }

    #[test]
    fn notice_dismissal_does_not_pass_stale_focus_to_the_next_alert() {
        run_alert_test(
            "notice_dismissal_does_not_pass_stale_focus_to_the_next_alert",
            notice_dismissal_does_not_pass_stale_focus_to_the_next_alert_impl,
        );
    }

    fn show_when_front_waits_for_the_owner_to_be_active_impl(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let mut host = cx.update(|cx| {
            let sheets = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            LinuxAlertHost::new(sheets.modal(), pm_shell::scale().clone(), cx)
        });
        let (_root, vcx) = cx.add_window_view(|_, cx| PriorFocus {
            focus: cx.focus_handle().tab_stop(true),
        });
        let mut vcx = vcx.clone();
        let owner =
            vcx.update(|window, _| WindowRef::new(window.window_handle().window_id().as_u64()));
        vcx.deactivate_window();

        let answer = cx.update(|cx| host.show_when_front(&owner, alert(), cx));
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        assert_eq!(host.registry.borrow().active(&owner), None);

        vcx.update(|window, _| window.activate());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();

        assert_eq!(host.registry.borrow().active(&owner), Some(answer.modal));
        assert!(cx.update(|cx| host.press_escape(&owner, cx)));
        assert_eq!(
            answer
                .answer
                .try_recv()
                .unwrap()
                .map(|outcome| outcome.action),
            Some("cancel")
        );
    }

    #[test]
    fn show_when_front_waits_for_the_owner_to_be_active() {
        run_alert_test(
            "show_when_front_waits_for_the_owner_to_be_active",
            show_when_front_waits_for_the_owner_to_be_active_impl,
        );
    }

    #[test]
    fn a_background_lane_question_takes_its_escape_answer() {
        let outcome = super::lane_escape(&alert()).unwrap();
        assert_eq!(outcome.action, "cancel");
        assert_eq!(outcome.suppressed, None);
    }
}
