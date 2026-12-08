//! GPUI alert presenter on Linux. Product code owns the portable blueprint;
//! this host owns modal placement, focus and keyboard-equivalent dispatch.

use crate::linux::sheet::EmbeddedModalHost;
use crate::seams::alert::{Alert, AlertHandle, AlertHost, AlertOutcome, AlertStyle, Key, keyed};
use crate::seams::modal::{ModalContentFactory, ModalHost, ModalId, ModalPlacement};
use crate::seams::window::WindowRef;
use gpui::{prelude::*, *};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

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
            message: self.alert.message.clone(),
            informative: self.alert.informative.clone(),
            critical: self.alert.style == AlertStyle::Critical,
            buttons: self
                .alert
                .buttons
                .iter()
                .map(|button| ButtonVisual {
                    label: button.label.to_string(),
                    default: button.default,
                    destructive: button.destructive,
                })
                .collect(),
            suppression: self.alert.suppression.as_ref().map(|suppression| {
                (
                    suppression.label.to_string(),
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

    fn active_state(&self) -> Option<(ModalId, Rc<dyn AlertState>)> {
        self.owners
            .values()
            .find_map(|id| self.state(*id).map(|state| (*id, state)))
    }

    fn owner_has_alerts(&self, owner: &WindowRef) -> bool {
        let key = owner.key();
        self.owners.contains_key(&key)
            || self
                .pending
                .get(&key)
                .is_some_and(|pending| !pending.is_empty())
    }

    fn insert(&mut self, id: ModalId, state: Rc<dyn AlertState>) -> bool {
        let owner = state.owner_key();
        let queued = self.owners.contains_key(&owner);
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

/// Linux implementation of the portable alert seam over the embedded modal
/// slot introduced for GPUI sheets.
pub(crate) struct LinuxAlertHost {
    modal: EmbeddedModalHost,
    registry: Rc<RefCell<AlertRegistry>>,
    presenter: Entity<AlertPresenter>,
}

impl LinuxAlertHost {
    pub(crate) fn new(modal: EmbeddedModalHost, tokens: pm_design::Tokens, cx: &mut App) -> Self {
        let registry = Rc::new(RefCell::new(AlertRegistry::default()));
        let presenter =
            cx.new(|cx| AlertPresenter::new(registry.clone(), modal.clone(), tokens, cx));
        Self {
            modal,
            registry,
            presenter,
        }
    }

    fn restore_focus(owner: u64, focus: Option<FocusHandle>, cx: &mut App) {
        let Some(focus) = focus else { return };
        let target = cx
            .windows()
            .into_iter()
            .find(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        window.window_handle().window_id().as_u64() == owner
                    })
                    .unwrap_or(false)
            })
            .or_else(|| cx.windows().into_iter().next());
        if let Some(target) = target {
            cx.defer(move |cx| {
                let _ = target.update(cx, |_, window, cx| focus.focus(window, cx));
            });
        }
    }

    fn present(&mut self, id: ModalId, cx: &mut App) {
        let content = presenter_content(&self.presenter);
        self.modal.present(id, content, cx);
        self.presenter.update(cx, |_, cx| cx.notify());
    }

    fn present_now(&mut self, id: ModalId) {
        let content = presenter_content(&self.presenter);
        self.modal.present_now(id, content);
    }

    fn present_next(&mut self, owner: u64, cx: &mut App) {
        let next = self.registry.borrow_mut().pop_pending(owner);
        if let Some(next) = next {
            self.present(next, cx);
        }
    }

    fn present_next_now(&mut self, owner: u64) {
        let next = self.registry.borrow_mut().pop_pending(owner);
        if let Some(next) = next {
            self.present_now(next);
        }
    }

    fn remove_and_present(&mut self, id: ModalId, cx: &mut App) {
        let Some((owner, state)) = self.registry.borrow_mut().remove(id) else {
            return;
        };
        self.modal.dismiss(id, cx);
        Self::restore_focus(owner, state.return_focus(), cx);
        self.present_next(owner, cx);
        self.presenter.update(cx, |_, cx| cx.notify());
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
        let queued = self.registry.borrow_mut().insert(modal, state);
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
        // Linux alerts are embedded in their owning window rather than attached
        // by the window server, so there is no separate frontmost-window jump.
        self.show(owner, alert, cx)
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
                self.modal.dismiss_now(id);
                if let Some((owner, _)) = removed {
                    self.present_next_now(owner);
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
            focus_handles: BTreeMap::new(),
            focus_order: Vec::new(),
        }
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
        self.modal.dismiss(id, cx);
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
        &mut self,
        id: ModalId,
        index: usize,
        button: &ButtonVisual,
        focus: Option<&FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let tokens = &self.tokens;
        let danger = button.destructive;
        let default = button.default;
        div()
            .id(format!("alert-button-{}-{index}", id.0))
            .debug_selector(|| format!("alert-button-{}-{index}", id.0))
            .role(Role::Button)
            .aria_label(button.label.clone())
            .flex()
            .items_center()
            .justify_center()
            .h(px(tokens.metrics.control))
            .min_w(px(80.))
            .px(px(tokens.space.md))
            .rounded(px(tokens.radius.md))
            .bg(rgb(if default {
                tokens.colors.accent
            } else if danger {
                tokens.colors.danger
            } else {
                tokens.colors.fill
            }))
            .text_color(rgb(if default || danger {
                tokens.colors.selected_text
            } else {
                tokens.colors.text
            }))
            .child(button.label.clone())
            .cursor_pointer()
            .when_some(focus, |button, focus| button.track_focus(focus))
            .focus_visible_style(|style| style.bg(rgb(tokens.colors.selected_fill)))
            .hover_style(|style| {
                style.bg(rgb(if default || danger {
                    tokens.colors.accent
                } else {
                    tokens.colors.fill_strong
                }))
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.finish(id, |state| state.press_index(index), window, cx);
            }))
    }
}

impl Render for AlertPresenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((id, state)) = self.registry.borrow().active_state() else {
            self.focus_handles.clear();
            self.focus_order.clear();
            return div().into_any_element();
        };
        if !state.focus_captured() {
            state.capture_focus(window.focused(cx));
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
        let outer_radius = tokens.radius.xl;
        let inset = tokens.space.xs;
        let nested = tokens.radius.nested(outer_radius, inset);
        let suppression = visual.suppression.clone().map(|(label, checked)| {
            let box_radius = tokens.radius.nested(tokens.radius.sm, 2.);
            div()
                .id(format!("alert-suppression-{}", id.0))
                .debug_selector(|| format!("alert-suppression-{}", id.0))
                .role(Role::CheckBox)
                .aria_label(label.clone())
                .flex()
                .items_center()
                .gap(px(tokens.space.sm))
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
                        .w(px(16.))
                        .h(px(16.))
                        .rounded(px(box_radius))
                        .border_1()
                        .border_color(rgb(tokens.colors.hairline))
                        .bg(rgb(if checked {
                            tokens.colors.accent
                        } else {
                            tokens.colors.field
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.))
                        .text_color(rgb(tokens.colors.selected_text))
                        .child(if checked { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(px(tokens.typography.body))
                        .text_color(rgb(tokens.colors.text))
                        .child(label),
                )
                .into_any_element()
        });
        let buttons = visual
            .buttons
            .iter()
            .enumerate()
            .map(|(index, button)| {
                self.button(id, index, button, focuses.get(index), cx)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let registry_id = id;
        div()
            .id("linux-alert-layer")
            .size_full()
            .occlude()
            .bg(hsla(0., 0., 0., 0.28))
            .flex()
            .justify_center()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .id("linux-alert")
                    .debug_selector(|| "linux-alert".into())
                    .role(Role::AlertDialog)
                    .aria_label(visual.message.clone())
                    .mt(px(tokens.space.xl * 2.))
                    .w(px(460.))
                    .max_w(relative(0.9))
                    .p(px(tokens.space.lg))
                    .rounded(px(outer_radius))
                    .bg(rgb(tokens.colors.panel_secondary))
                    .text_color(rgb(tokens.colors.text))
                    .text_size(px(tokens.typography.body))
                    .shadow(pm_shell::kit::shadows(&tokens, pm_design::Elevation::Menu))
                    .when(visual.critical, |dialog| {
                        dialog.border_1().border_color(rgb(tokens.colors.danger))
                    })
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
                            .text_size(px(tokens.typography.heading))
                            .font_weight(FontWeight::SEMIBOLD)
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
                                .mt(px(tokens.space.sm))
                                .text_color(rgb(tokens.colors.secondary))
                                .child(visual.informative.clone()),
                        )
                    })
                    .when_some(suppression, |dialog, suppression| {
                        dialog.child(div().mt(px(tokens.space.md)).child(suppression))
                    })
                    .child(
                        div()
                            .mt(px(tokens.space.lg))
                            .flex()
                            .flex_row_reverse()
                            .justify_end()
                            .gap(px(tokens.space.sm))
                            .children(buttons),
                    )
                    .child(
                        // Keep the nested radius calculation live in the alert
                        // surface vocabulary; future accessory wells use it.
                        div().w(px(0.)).h(px(0.)).rounded(px(nested)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{AlertPresenter, LinuxAlertHost};
    use crate::linux::sheet::LinuxSheetHost;
    use crate::seams::alert::{Alert, AlertHost, Button};
    use crate::seams::modal::{ModalHost, ModalPlacement};
    use crate::seams::window::WindowRef;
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

    fn answering_restores_the_owner_focus_the_alert_captured_impl(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let mut host = cx.update(|cx| {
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
}
