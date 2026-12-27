//! Embedded GPUI sheets on Linux. The portable model lives in `seams::sheet`;
//! this presenter owns only controls, placement and event translation.

use crate::colour_model::Color;
use crate::colour_picker::{self, Picker};
use crate::seams::modal::{ModalContentFactory, ModalHost, ModalId, ModalPlacement};
use crate::seams::sheet::{
    EditPolicy, OpenSheetHandle, SheetBlueprint, SheetChoiceStyle, SheetError, SheetEvent,
    SheetHost, SheetId, SheetKeyCommand, SheetNoteKind, SheetRowNote, SheetRowSpec,
    sheet_key_action, surface_blueprint,
};
use crate::seams::window::WindowRef;
use crate::surfaces::dialog_model::Surface;
use crate::surfaces::sheet_layout::SheetLayout;
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text};
use pm_shell::kit::{self, Button as KitButton, Kit, Recipes, editing_edge, ink, well_edge};
use pm_shell::motion::Motion;
use pm_shell::symbol::Weight;
use pm_shell::text_input::{Edit as FieldEdit, TextInputKind, TextInputView as Field};
use std::collections::BTreeMap;
use std::{cell::RefCell, rc::Rc};

fn checkmark_icon(size: f32, color: u32) -> Div {
    div().flex_none().size(px(size)).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let at = |x: f32, y: f32| bounds.origin + point(px(x * w), px(y * h));
                let mut path = PathBuilder::stroke(px(1.6));
                path.move_to(at(0.18, 0.52));
                path.line_to(at(0.42, 0.76));
                path.line_to(at(0.84, 0.24));
                if let Ok(built) = path.build() {
                    window.paint_path(built, rgb(color));
                }
            },
        )
        .size_full(),
    )
}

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
struct SheetState {
    owner: WindowRef,
    blueprint: SheetBlueprint,
    first: Option<String>,
    first_focused: bool,
    events: async_channel::Sender<SheetEvent>,
    text: BTreeMap<String, String>,
    edit: BTreeMap<String, EditPolicy>,
    popups: BTreeMap<String, usize>,
    swatches: BTreeMap<String, String>,
    seeded_swatches: BTreeMap<String, String>,
    enabled: BTreeMap<String, bool>,
    descriptions: BTreeMap<String, (String, u32)>,
    marks: BTreeMap<String, (Option<usize>, u32)>,
    toggles: BTreeMap<String, bool>,
    writes: BTreeMap<String, u64>,
    return_focus: Option<FocusHandle>,
}

impl SheetState {
    fn new(
        owner: WindowRef,
        blueprint: SheetBlueprint,
        first: Option<&str>,
        events: async_channel::Sender<SheetEvent>,
    ) -> Self {
        let mut text = BTreeMap::new();
        let mut edit = BTreeMap::new();
        let mut popups = BTreeMap::new();
        let mut swatches = BTreeMap::new();
        let mut enabled = BTreeMap::new();
        let mut toggles = BTreeMap::new();
        for row in &blueprint.rows {
            match row {
                SheetRowSpec::Text(row) => {
                    text.insert(row.id.clone(), row.value.clone());
                    edit.insert(row.id.clone(), row.edit);
                    enabled.insert(row.id.clone(), row.enabled);
                }
                SheetRowSpec::Number(row) => {
                    text.insert(row.id.clone(), row.value.clone());
                    edit.insert(row.id.clone(), row.edit);
                    enabled.insert(row.id.clone(), row.enabled);
                }
                SheetRowSpec::Pair(row) => {
                    text.insert(row.first.id.clone(), row.first.value.clone());
                    text.insert(row.second.id.clone(), row.second.value.clone());
                    edit.insert(row.first.id.clone(), row.edit);
                    edit.insert(row.second.id.clone(), row.edit);
                    enabled.insert(row.first.id.clone(), row.enabled);
                    enabled.insert(row.second.id.clone(), row.enabled);
                    if let Some(button) = &row.trailing_button {
                        enabled.insert(button.id.clone(), button.enabled);
                        toggles.insert(button.id.clone(), button.selected);
                    }
                }
                SheetRowSpec::Editor(row) => {
                    text.insert(row.id.clone(), row.value.clone());
                    edit.insert(row.id.clone(), row.edit);
                }
                SheetRowSpec::Popup(row) => {
                    popups.insert(row.id.clone(), row.selected);
                    enabled.insert(row.id.clone(), row.enabled);
                }
                SheetRowSpec::Swatch(row) => {
                    swatches.insert(row.id.clone(), row.value.clone());
                    enabled.insert(row.id.clone(), row.enabled);
                }
                SheetRowSpec::Choice(row) => {
                    toggles.insert(row.id.clone(), row.selected);
                    enabled.insert(row.id.clone(), row.enabled);
                }
                SheetRowSpec::Heading(_) => {}
                SheetRowSpec::Button(button) => {
                    enabled.insert(button.id.clone(), button.enabled);
                    toggles.insert(button.id.clone(), button.selected);
                }
            }
        }
        let seeded_swatches = swatches.clone();
        Self {
            owner,
            blueprint,
            first: first.map(str::to_owned),
            first_focused: false,
            events,
            text,
            edit,
            popups,
            swatches,
            seeded_swatches,
            enabled,
            descriptions: BTreeMap::new(),
            marks: BTreeMap::new(),
            toggles,
            writes: BTreeMap::new(),
            return_focus: None,
        }
    }

    fn send(&self, event: SheetEvent) {
        let _ = self.events.try_send(event);
    }

    fn cancel_button(&self) -> Option<String> {
        self.blueprint.rows.iter().find_map(|row| match row {
            SheetRowSpec::Button(button) if button.cancel => Some(button.id.clone()),
            _ => None,
        })
    }

    fn key_actions(&self) -> Option<(String, String)> {
        if !self.blueprint.sheet_keys {
            return None;
        }
        let mut submit = None;
        let mut cancel = None;
        for row in &self.blueprint.rows {
            if let SheetRowSpec::Button(button) = row {
                if button.default {
                    submit = Some(button.id.clone());
                }
                if button.cancel {
                    cancel = Some(button.id.clone());
                }
            }
        }
        Some((submit?, cancel?))
    }

    fn button_enabled(&self, id: &str) -> bool {
        self.enabled.get(id).copied().unwrap_or_else(|| {
            self.blueprint
                .button(id)
                .is_some_and(|button| button.enabled)
        })
    }
}

fn present_modal_content(registry: &mut SheetRegistry, id: ModalId, content: ModalContentFactory) {
    registry.modal_content.insert(id, content);
    if let Some(placement) = registry.modal_placements.get(&id) {
        let owner = placement.owner().key();
        registry.modal_active.insert(owner, id);
    }
}

fn dismiss_modal(registry: &mut SheetRegistry, id: ModalId) {
    dismiss_modal_inner(registry, id, true);
}

fn dismiss_modal_inner(registry: &mut SheetRegistry, id: ModalId, notify_cleared: bool) {
    registry.modal_content.remove(&id);
    if let Some(placement) = registry.modal_placements.remove(&id) {
        let owner_ref = placement.owner().clone();
        let owner = owner_ref.key();
        if registry.modal_active.get(&owner) == Some(&id) {
            registry.modal_active.remove(&owner);
        }
        if notify_cleared && !registry.modal_active.contains_key(&owner) {
            let listeners = registry.modal_cleared.clone();
            for listener in listeners {
                let _ = listener.try_send(owner_ref.clone());
            }
            registry
                .modal_cleared
                .retain(|listener| !listener.is_closed());
        }
    }
}

struct SheetRegistry {
    sheets: BTreeMap<SheetId, Rc<RefCell<SheetState>>>,
    owners: BTreeMap<u64, SheetId>,
    sheet_modals: BTreeMap<SheetId, ModalId>,
    modal_placements: BTreeMap<ModalId, ModalPlacement>,
    modal_active: BTreeMap<u64, ModalId>,
    modal_content: BTreeMap<ModalId, ModalContentFactory>,
    modal_cleared: Vec<async_channel::Sender<WindowRef>>,
    next_modal: u64,
}

impl Default for SheetRegistry {
    fn default() -> Self {
        Self {
            sheets: BTreeMap::new(),
            owners: BTreeMap::new(),
            sheet_modals: BTreeMap::new(),
            modal_placements: BTreeMap::new(),
            modal_active: BTreeMap::new(),
            modal_content: BTreeMap::new(),
            modal_cleared: Vec::new(),
            next_modal: 0,
        }
    }
}

/// The embedded Linux modal owner. GPUI is immediate-mode: content is handed
/// to the shell for the frame in which it is presented, while this registry
/// retains ownership, placement and dismissal state across frames.
#[derive(Clone)]
pub struct EmbeddedModalHost {
    registry: Rc<RefCell<SheetRegistry>>,
}

impl EmbeddedModalHost {
    fn new(registry: Rc<RefCell<SheetRegistry>>) -> Self {
        Self { registry }
    }

    /// Present without an app-context renewal. The GPUI implementation only
    /// records ownership here; the next frame reads the registry. Alert
    /// dismissal paths need this form because the portable seam's dismissal
    /// query is synchronous and carries no `App`.
    pub(crate) fn present_now(&mut self, id: ModalId, content: ModalContentFactory) {
        present_modal_content(&mut self.registry.borrow_mut(), id, content);
    }

    /// Dismiss without an app-context renewal; see [`Self::present_now`].
    pub(crate) fn dismiss_now(&mut self, id: ModalId) {
        dismiss_modal(&mut self.registry.borrow_mut(), id);
    }

    /// Dismiss an alert-owned modal. Alert presentation is already promoted
    /// by the alert host, so the sheet-slot listeners must not race it.
    pub(crate) fn dismiss_alert_now(&mut self, id: ModalId) {
        dismiss_modal_inner(&mut self.registry.borrow_mut(), id, false);
    }

    /// Listen for an owner's modal slot becoming empty. Alert queuing uses
    /// this rather than overwriting a sheet that is still on the slot.
    pub(crate) fn cleared_events(&self) -> async_channel::Receiver<WindowRef> {
        let (tx, rx) = async_channel::unbounded();
        self.registry.borrow_mut().modal_cleared.push(tx);
        rx
    }
}

impl ModalHost for EmbeddedModalHost {
    fn reserve(&mut self, placement: ModalPlacement) -> ModalId {
        let mut registry = self.registry.borrow_mut();
        registry.next_modal += 1;
        let id = ModalId(registry.next_modal);
        registry.modal_placements.insert(id, placement);
        id
    }

    fn present(&mut self, id: ModalId, content: ModalContentFactory, _cx: &mut App) {
        self.present_now(id, content);
    }

    fn update(&mut self, id: ModalId, content: ModalContentFactory, cx: &mut App) {
        self.present(id, content, cx);
    }

    fn dismiss(&mut self, id: ModalId, _cx: &mut App) {
        self.dismiss_now(id);
    }

    fn active(&self, owner: &WindowRef) -> Option<ModalId> {
        self.registry
            .borrow()
            .modal_active
            .get(&owner.key())
            .copied()
    }
}

struct FieldSlot {
    field: Entity<Field>,
    applied_write: u64,
    _events: Subscription,
    _blur: Subscription,
}

struct ColourSlot {
    picker: Entity<Picker>,
    _events: Subscription,
}

pub struct LinuxSheetHost {
    registry: Rc<RefCell<SheetRegistry>>,
    presenter: Entity<SheetPresenter>,
    next: u64,
}

impl LinuxSheetHost {
    pub fn new(tokens: pm_design::Tokens, cx: &mut App) -> Self {
        let registry = Rc::new(RefCell::new(SheetRegistry::default()));
        let presenter_registry = registry.clone();
        let presenter = cx.new(|cx| SheetPresenter::new(presenter_registry, tokens, cx));
        Self {
            registry,
            presenter,
            next: 0,
        }
    }

    pub fn modal(&self) -> EmbeddedModalHost {
        EmbeddedModalHost::new(self.registry.clone())
    }

    #[cfg(test)]
    pub fn modal_element(&self) -> Option<AnyElement> {
        self.modal_slot(None)
    }

    /// A floating panel's questions must never appear in a different window.
    pub fn modal_element_for(&self, owner: &WindowRef) -> Option<AnyElement> {
        self.modal_slot(Some(owner))
    }

    fn modal_slot(&self, owner: Option<&WindowRef>) -> Option<AnyElement> {
        let content = {
            let registry = self.registry.borrow();
            let lookup = |id| registry.modal_content.get(id).cloned();
            match owner {
                Some(owner) => registry.modal_active.get(&owner.key()).and_then(lookup),
                None => registry.modal_active.values().find_map(lookup),
            }
        }?;
        Some(
            div()
                .id("linux-modal-slot")
                .absolute()
                .inset_0()
                // The window behind a sheet takes no clicks, drags or scrolls.
                .occlude()
                .child(content())
                .into_any_element(),
        )
    }

    pub fn has_active_modal_for(&self, owner: &WindowRef) -> bool {
        let registry = self.registry.borrow();
        registry
            .modal_active
            .get(&owner.key())
            .is_some_and(|id| registry.modal_content.contains_key(id))
    }

    pub fn swatch(&self, sheet: SheetId, id: &str) -> Option<String> {
        self.state(sheet)
            .and_then(|state| state.borrow().swatches.get(id).cloned())
    }

    pub fn return_focus(&self, sheet: SheetId) -> Option<FocusHandle> {
        self.state(sheet)
            .and_then(|state| state.borrow().return_focus.clone())
    }

    pub fn notify(&self, cx: &mut App) {
        self.presenter.update(cx, |_, cx| cx.notify());
    }

    #[cfg(test)]
    pub fn presenter(&self) -> Entity<SheetPresenter> {
        self.presenter.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_swatch(&mut self, sheet: SheetId, id: &str, value: &str) {
        if let Some(state) = self.state(sheet) {
            state.borrow_mut().swatches.insert(id.into(), value.into());
        }
    }

    #[cfg(test)]
    pub(crate) fn description(&self, sheet: SheetId, id: &str) -> Option<String> {
        self.state(sheet).and_then(|state| {
            state
                .borrow()
                .descriptions
                .get(id)
                .map(|(text, _)| text.clone())
        })
    }

    #[cfg(test)]
    pub(crate) fn mark_state(&self, sheet: SheetId, id: &str) -> Option<(Option<usize>, u32)> {
        self.state(sheet)
            .and_then(|state| state.borrow().marks.get(id).copied())
    }

    fn state(&self, sheet: SheetId) -> Option<Rc<RefCell<SheetState>>> {
        self.registry.borrow().sheets.get(&sheet).cloned()
    }
}

impl SheetHost for LinuxSheetHost {
    fn open_surface(
        &mut self,
        owner: &WindowRef,
        surface: Surface,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError> {
        self.open_blueprint(owner, surface_blueprint(&surface), first)
    }

    fn open_blueprint(
        &mut self,
        owner: &WindowRef,
        blueprint: SheetBlueprint,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError> {
        blueprint.validate()?;
        let owner_key = owner.key();
        let mut registry = self.registry.borrow_mut();
        if registry.owners.contains_key(&owner_key) {
            return Err(SheetError::OwnerBusy);
        }
        self.next += 1;
        let id = SheetId(self.next);
        let (events, rx) = async_channel::unbounded();
        let state = Rc::new(RefCell::new(SheetState::new(
            owner.clone(),
            blueprint,
            first,
            events,
        )));
        registry.next_modal += 1;
        let modal = ModalId(registry.next_modal);
        registry
            .modal_placements
            .insert(modal, ModalPlacement::Sheet(owner.clone()));
        let presenter = self.presenter.downgrade();
        let content: ModalContentFactory = Rc::new(move || {
            presenter.upgrade().map_or_else(
                || div().into_any_element(),
                |presenter| div().size_full().child(presenter).into_any_element(),
            )
        });
        present_modal_content(&mut registry, modal, content);
        registry.sheets.insert(id, state);
        registry.sheet_modals.insert(id, modal);
        registry.owners.insert(owner_key, id);
        Ok(OpenSheetHandle { id, events: rx })
    }

    fn text(&self, sheet: SheetId, id: &str) -> String {
        self.state(sheet)
            .and_then(|state| state.borrow().text.get(id).cloned())
            .unwrap_or_default()
    }

    fn popup(&self, sheet: SheetId, id: &str) -> Option<usize> {
        self.state(sheet)
            .and_then(|state| state.borrow().popups.get(id).copied())
    }

    fn select(&mut self, sheet: SheetId, id: &str, index: usize) {
        if let Some(state) = self.state(sheet) {
            state.borrow_mut().popups.insert(id.into(), index);
        }
    }

    fn choice(&self, sheet: SheetId, id: &str) -> bool {
        self.state(sheet)
            .and_then(|state| state.borrow().toggles.get(id).copied())
            .unwrap_or(false)
    }

    fn set_choice(&mut self, sheet: SheetId, id: &str, selected: bool) {
        if let Some(state) = self.state(sheet) {
            state.borrow_mut().toggles.insert(id.into(), selected);
        }
    }

    fn set_text(&mut self, sheet: SheetId, id: &str, value: &str) {
        if let Some(state) = self.state(sheet) {
            let mut state = state.borrow_mut();
            state.text.insert(id.into(), value.into());
            *state.writes.entry(id.into()).or_insert(0) += 1;
        }
    }

    fn enable(&mut self, sheet: SheetId, id: &str, enabled: bool) {
        if let Some(state) = self.state(sheet) {
            state.borrow_mut().enabled.insert(id.into(), enabled);
        }
    }

    fn describe(&mut self, sheet: SheetId, id: &str, text: &str, rgb: u32) {
        if let Some(state) = self.state(sheet) {
            state
                .borrow_mut()
                .descriptions
                .insert(id.into(), (text.into(), rgb));
        }
    }

    fn mark(&mut self, sheet: SheetId, id: &str, utf16_offset: Option<usize>, rgb: u32) {
        if let Some(state) = self.state(sheet) {
            state
                .borrow_mut()
                .marks
                .insert(id.into(), (utf16_offset, rgb));
        }
    }

    fn changed_colour(&self, sheet: SheetId, id: &str) -> Option<String> {
        let state = self.state(sheet)?;
        let state = state.borrow();
        let colour = state.swatches.get(id)?;
        (state.seeded_swatches.get(id) != Some(colour)).then_some(colour.clone())
    }

    fn close(&mut self, sheet: SheetId) {
        let mut registry = self.registry.borrow_mut();
        if let Some(state) = registry.sheets.remove(&sheet) {
            let owner = state.borrow().owner.key();
            if registry.owners.get(&owner) == Some(&sheet) {
                registry.owners.remove(&owner);
            }
            if let Some(modal) = registry.sheet_modals.remove(&sheet) {
                dismiss_modal(&mut registry, modal);
            }
        }
    }
}

pub struct SheetPresenter {
    registry: Rc<RefCell<SheetRegistry>>,
    tokens: pm_design::Tokens,
    motion: Motion<u64>,
    fields: BTreeMap<String, FieldSlot>,
    focus_handles: BTreeMap<String, FocusHandle>,
    focus_order: Vec<(String, FocusHandle)>,
    active_sheet: Option<SheetId>,
    popup: Option<String>,
    colour: Option<(String, ColourSlot)>,
}

impl SheetPresenter {
    fn new(
        registry: Rc<RefCell<SheetRegistry>>,
        tokens: pm_design::Tokens,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            registry,
            tokens,
            motion: Motion::default(),
            fields: BTreeMap::new(),
            focus_handles: BTreeMap::new(),
            focus_order: Vec::new(),
            active_sheet: None,
            popup: None,
            colour: None,
        }
    }

    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    /// Draws the sheet, and the fields it already has, in `tokens`.
    fn follow_tokens(&mut self, tokens: &pm_design::Tokens, cx: &mut Context<Self>) {
        if self.tokens == *tokens {
            return;
        }
        self.tokens = tokens.clone();
        for slot in self.fields.values() {
            slot.field.update(cx, |field, cx| {
                field.tokens = tokens.clone();
                cx.notify();
            });
        }
    }

    fn active(&self) -> Option<(SheetId, Rc<RefCell<SheetState>>)> {
        self.registry
            .borrow()
            .sheets
            .iter()
            .next()
            .map(|(id, state)| (*id, state.clone()))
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

    fn send_action(registry: &Rc<RefCell<SheetRegistry>>, sheet: SheetId, action: &str) {
        Self::send_event(registry, sheet, SheetEvent::Action(action.into()));
    }

    fn send_event(registry: &Rc<RefCell<SheetRegistry>>, sheet: SheetId, event: SheetEvent) {
        if let Some(state) = registry.borrow().sheets.get(&sheet) {
            state.borrow().send(event);
        }
    }

    fn send_key_action(registry: &Rc<RefCell<SheetRegistry>>, sheet: SheetId, action: &str) {
        if let Some(state) = registry.borrow().sheets.get(&sheet)
            && state.borrow().button_enabled(action)
        {
            state.borrow().send(SheetEvent::Action(action.into()));
        }
    }

    fn field_event(
        &mut self,
        sheet: SheetId,
        id: String,
        edit: &FieldEdit,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.registry.borrow().sheets.get(&sheet).cloned() else {
            return;
        };
        let (event, key_event) = {
            let mut state = state.borrow_mut();
            match edit {
                FieldEdit::Input(value) => {
                    state.text.insert(id.clone(), value.clone());
                    let policy = state
                        .edit
                        .get(&id)
                        .copied()
                        .unwrap_or(EditPolicy::CONTINUOUS);
                    (
                        policy.continuous.then_some(SheetEvent::Changed {
                            id: id.clone(),
                            value: value.clone(),
                        }),
                        None,
                    )
                }
                FieldEdit::Commit(value) => {
                    state.text.insert(id.clone(), value.clone());
                    (
                        Some(SheetEvent::Committed {
                            id: id.clone(),
                            value: value.clone(),
                        }),
                        None,
                    )
                }
                FieldEdit::Enter => (None, Some(SheetKeyCommand::Submit)),
                FieldEdit::Cancel => (None, Some(SheetKeyCommand::Cancel)),
                FieldEdit::Revert(value) => {
                    state.text.insert(id.clone(), value.clone());
                    (None, None)
                }
                FieldEdit::Key(_) | FieldEdit::Scrub(_) | FieldEdit::FinishScrub(_) => (None, None),
            }
            .pipe(|(event, key)| {
                let key_action = key.and_then(|command| {
                    sheet_key_action(state.key_actions().as_ref(), command)
                        .map(str::to_owned)
                        .or_else(|| {
                            (command == SheetKeyCommand::Cancel)
                                .then(|| state.cancel_button())
                                .flatten()
                        })
                });
                (event, key_action)
            })
        };
        if let Some(event) = event {
            state.borrow().send(event);
        }
        if let Some(action) = key_event {
            Self::send_key_action(&self.registry, sheet, &action);
        }
        cx.notify();
    }

    fn ensure_field(
        &mut self,
        sheet: SheetId,
        id: &str,
        value: &str,
        secure: bool,
        enabled: bool,
        write: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Field> {
        if let Some(slot) = self.fields.get_mut(id) {
            let publish = slot.applied_write != write;
            slot.applied_write = write;
            let field = slot.field.clone();
            field.update(cx, |field, cx| {
                field.disabled = !enabled;
                field.secure = secure;
                if publish {
                    field.set_value(value, cx);
                }
            });
            let _ = window;
            return field;
        }
        let field = cx.new(|cx| {
            let mut field = Field::new(value.into(), self.tokens.clone(), cx);
            field.secure = secure;
            field.disabled = !enabled;
            field
        });
        let blur = field.update(cx, |field, cx| {
            cx.on_blur(&field.focus, window, |field, _, cx| field.commit(cx))
        });
        let edit_id = id.to_owned();
        let events = cx.subscribe(&field, move |view, _, edit, cx| {
            view.field_event(sheet, edit_id.clone(), edit, cx);
        });
        self.fields.insert(
            id.into(),
            FieldSlot {
                field: field.clone(),
                applied_write: write,
                _events: events,
                _blur: blur,
            },
        );
        field
    }

    fn ensure_editor(
        &mut self,
        sheet: SheetId,
        id: &str,
        label: &str,
        value: &str,
        lines: usize,
        write: u64,
        mark: Option<(Option<usize>, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Field> {
        if let Some(slot) = self.fields.get_mut(id) {
            let publish = slot.applied_write != write;
            slot.applied_write = write;
            let field = slot.field.clone();
            field.update(cx, |field, cx| {
                field.disabled = false;
                field.secure = false;
                field.set_visible_lines(lines);
                if publish {
                    field.set_value(value, cx);
                }
                if let Some((offset, rgb)) = mark {
                    field.set_diagnostic_mark(offset, rgb, cx);
                }
            });
            let _ = window;
            return field;
        }
        let field = cx.new(|cx| {
            let mut field = Field::with_kind(
                TextInputKind::Multiline,
                label,
                value.into(),
                self.tokens.clone(),
                cx,
            );
            field.set_visible_lines(lines);
            if let Some((offset, rgb)) = mark {
                field.set_diagnostic_mark(offset, rgb, cx);
            }
            field
        });
        let blur = field.update(cx, |field, cx| {
            cx.on_blur(&field.focus, window, |field, _, cx| field.commit(cx))
        });
        let edit_id = id.to_owned();
        let events = cx.subscribe(&field, move |view, _, edit, cx| {
            view.field_event(sheet, edit_id.clone(), edit, cx);
        });
        self.fields.insert(
            id.into(),
            FieldSlot {
                field: field.clone(),
                applied_write: write,
                _events: events,
                _blur: blur,
            },
        );
        field
    }

    fn open_colour(
        &mut self,
        sheet: SheetId,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.colour.as_ref().is_some_and(|(open, _)| open == id) {
            self.colour = None;
            cx.notify();
            return;
        }
        let Some(state) = self.registry.borrow().sheets.get(&sheet).cloned() else {
            return;
        };
        let value = state.borrow().swatches.get(id).cloned().unwrap_or_default();
        let color = Color::parse_draft(&value, "Hex", 1.).unwrap_or(Color([0.5, 0.5, 0.5, 1.]));
        let picker = cx.new(|cx| {
            Picker::new(
                color,
                self.tokens.clone(),
                window,
                colour_picker::portal_sample_source(),
                cx,
            )
        });
        let edit_id = id.to_owned();
        let initial = value.clone();
        let events = cx.subscribe(&picker, move |view, _, edit, cx| {
            let Some(state) = view.registry.borrow().sheets.get(&sheet).cloned() else {
                return;
            };
            match edit {
                colour_picker::Edit::Value(hex) => {
                    state
                        .borrow_mut()
                        .swatches
                        .insert(edit_id.clone(), hex.clone());
                    state.borrow().send(SheetEvent::Action(edit_id.clone()));
                }
                colour_picker::Edit::Finish(commit) => {
                    if !commit {
                        state
                            .borrow_mut()
                            .swatches
                            .insert(edit_id.clone(), initial.clone());
                        state.borrow().send(SheetEvent::Action(edit_id.clone()));
                    }
                    view.colour = None;
                    cx.notify();
                }
                colour_picker::Edit::CancelDrag => {
                    state
                        .borrow_mut()
                        .swatches
                        .insert(edit_id.clone(), initial.clone());
                    state.borrow().send(SheetEvent::Action(edit_id.clone()));
                }
                colour_picker::Edit::Begin | colour_picker::Edit::Sample => {}
            }
        });
        self.colour = Some((
            id.into(),
            ColourSlot {
                picker,
                _events: events,
            },
        ));
        cx.notify();
    }

    fn note_text<'a>(
        &self,
        state: &'a SheetState,
        row_id: &str,
        note: Option<&'a SheetRowNote>,
    ) -> Option<(String, u32, Option<String>)> {
        if let Some((text, rgb)) = state.descriptions.get(row_id) {
            return Some((text.clone(), *rgb, None));
        }
        note.map(|note| {
            let rgb = match note.kind {
                SheetNoteKind::Muted => self.tokens.colors.muted,
                SheetNoteKind::Warning => self.tokens.colors.warning,
                SheetNoteKind::Danger => self.tokens.colors.danger,
            };
            (note.text.clone(), rgb, note.reserve.clone())
        })
    }

    fn row_frame(
        &self,
        id: &str,
        label: &str,
        control: AnyElement,
        note: Option<(String, u32, Option<String>)>,
        layout: SheetLayout,
    ) -> AnyElement {
        let tokens = &self.tokens;
        let row = div()
            .id(format!("sheet-row-{id}"))
            .debug_selector(|| format!("sheet-row-{id}"))
            .flex()
            .items_center()
            .min_h(px(layout.row as f32))
            .py(px(tokens.space.sm))
            .gap(px(tokens.space.lg))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_role(tokens, Text::Body)
                    .text_color(rgb(tokens.colors.text))
                    .child(linux_copy(label)),
            )
            .child(
                div()
                    .w(px(layout.value_column as f32))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(control),
            );
        if let Some((note, note_rgb, reserve)) = note {
            let note = linux_copy(&note);
            let reserved = reserve.as_deref().unwrap_or(&note);
            let lines = reserved
                .split('\n')
                .map(|line| line.len().max(1).div_ceil(72))
                .sum::<usize>() as f32;
            return div()
                .flex()
                .flex_col()
                .pb(px(tokens.space.xs))
                .child(row)
                .child(
                    div()
                        .id(format!("sheet-note-{id}"))
                        .debug_selector(|| format!("sheet-note-{id}"))
                        .min_h(px(lines
                            * tokens.typography.body
                            * tokens.typography.dense_leading))
                        .text_role(tokens, Text::Caption)
                        .text_color(rgb(note_rgb))
                        .child(note),
                )
                .into_any_element();
        }
        row.into_any_element()
    }

    fn field_well(
        &self,
        field: Entity<Field>,
        enabled: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let t = &self.tokens;
        let focused = field.read(cx).is_editing_in(window);
        let line_h = (t.typography.body * t.typography.dense_leading).ceil();
        let click_field = field.clone();
        div()
            .w_full()
            .h(px(t.metrics.control))
            .px(px(t.space.md))
            .flex()
            .items_center()
            .rounded(px(t.radius.sm))
            .bg(rgb(t.colors.field))
            .shadow(if focused {
                editing_edge(t)
            } else {
                well_edge(t)
            })
            .when(!enabled, |d| d.opacity(0.45))
            .when(enabled, |d| {
                d.cursor_text().on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    click_field.update(cx, |f, cx| f.focus_input(window, cx));
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(line_h))
                    .overflow_hidden()
                    .child(field),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn popup_control(
        &mut self,
        kit: &Kit,
        sheet: SheetId,
        id: &str,
        label: &str,
        items: &[String],
        selected: usize,
        enabled: bool,
        width: f64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = self.tokens.clone();
        let tokens = &tokens;
        let selected_label = items
            .get(selected)
            .filter(|item| !item.is_empty())
            .cloned()
            .unwrap_or_else(|| "Custom".into());
        let open = self.popup.as_deref() == Some(id);
        let focus = if enabled {
            let focus = self.control_focus(id, cx);
            self.register_focus(id, focus.clone());
            Some(focus)
        } else {
            None
        };
        let popup_id = id.to_owned();
        let (ring, ring_w, _) = tokens.focus_ring();
        let mut control = div()
            .id(format!("sheet-popup-{id}"))
            .debug_selector(|| format!("sheet-popup-{id}"))
            .role(Role::Button)
            .aria_label(label.to_owned())
            .relative()
            .w_full()
            .h(px(tokens.metrics.control))
            .px(px(tokens.space.md))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(tokens.space.sm))
            .rounded(px(tokens.radius.sm))
            .bg(rgb(tokens.colors.field))
            .shadow(well_edge(tokens))
            .text_role(tokens, Text::Body)
            .text_color(rgb(if enabled {
                tokens.colors.text
            } else {
                tokens.colors.muted
            }))
            .when(!enabled, |d| d.opacity(0.45))
            .child(div().flex_1().min_w_0().truncate().child(selected_label))
            .child(kit.symbol(
                "chevron.down",
                tokens.metrics.symbol_inline - 2.,
                Weight::Medium,
                tokens.colors.muted,
            ));
        if enabled {
            control = control
                .cursor_pointer()
                .hover_style(|s| s.bg(rgb(tokens.colors.hover)))
                .focus_visible_style(move |s| s.border(px(ring_w)).border_color(rgb(ring)));
            if let Some(focus) = focus {
                control = control.track_focus(&focus);
            }
            control = control.on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.popup = if view.popup.as_deref() == Some(popup_id.as_str()) {
                    None
                } else {
                    Some(popup_id.clone())
                };
                cx.notify();
            }));
        }
        if open {
            let row_radius = tokens.radius.nested(tokens.radius.lg, tokens.space.xs);
            let menu_id = id.to_owned();
            control = control.child(
                div().absolute().top(px(tokens.metrics.control + tokens.space.xs)).right_0().child(
                    deferred(
                        anchored().snap_to_window().child(
                            kit.menu()
                                .id(format!("sheet-popup-menu-{id}"))
                                .role(Role::Menu)
                                .min_w(px(width as f32))
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                                    view.popup = None;
                                    cx.notify();
                                }))
                                .children(items.iter().enumerate().map(|(index, item)| {
                                    if item.is_empty() {
                                        return kit
                                            .separator()
                                            .mx(px(tokens.space.sm))
                                            .my(px(tokens.space.xs))
                                            .into_any_element();
                                    }
                                    let row_id = menu_id.clone();
                                    let k = kit::key(&format!("sheet-popup-{id}-{index}"));
                                    let is_selected = index == selected;
                                    let row = div()
                                        .id(format!("sheet-popup-item-{id}-{index}"))
                                        .relative()
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .gap(px(tokens.space.sm))
                                        .h(px(tokens.metrics.row))
                                        .pl(px(tokens.space.sm))
                                        .pr(px(tokens.space.md))
                                        .rounded(px(row_radius))
                                        .role(Role::MenuItem)
                                        .aria_label(item.clone())
                                        .cursor_pointer()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .justify_center()
                                                .w(px(tokens.metrics.symbol_inline))
                                                .when(is_selected, |d| {
                                                    d.child(checkmark_icon(
                                                        tokens.metrics.symbol_inline,
                                                        tokens.colors.text,
                                                    ))
                                                }),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().child(item.clone()))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            cx.stop_propagation();
                                            view.popup = None;
                                            if let Some(state) =
                                                view.registry.borrow().sheets.get(&sheet).cloned()
                                            {
                                                state
                                                    .borrow_mut()
                                                    .popups
                                                    .insert(row_id.clone(), index);
                                                state
                                                    .borrow()
                                                    .send(SheetEvent::Action(row_id.clone()));
                                            }
                                            cx.notify();
                                        }));
                                    kit.wash(row, k, row_radius).into_any_element()
                                })),
                        ),
                    )
                    .priority(3),
                ),
            );
        }
        control.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn button_element(
        &self,
        kit: &Kit,
        sheet: SheetId,
        spec: &crate::seams::sheet::SheetButtonSpec,
        enabled: bool,
        focus: Option<&FocusHandle>,
        leading_destructive: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let spec = spec.clone();
        let tokens = &self.tokens;
        let action = spec.id.clone();
        let (ring, ring_w, _) = tokens.focus_ring();
        if spec.id == "link" {
            let linked = self
                .active()
                .and_then(|(_, state)| state.borrow().toggles.get(&spec.id).copied())
                .unwrap_or(spec.selected);
            let label = spec
                .tooltip
                .clone()
                .or_else(|| spec.accessibility_label.clone())
                .unwrap_or_else(|| "Lock aspect ratio".into());
            let btn = kit
                .icon_button(format!("sheet-button-{}", spec.id), "link", label, linked)
                .debug_selector(|| format!("sheet-button-{}", spec.id));
            return btn
                .when(!enabled, |d| d.opacity(0.45))
                .when(enabled, |button| {
                    let key_spec_id = spec.id.clone();
                    let key_selected = spec.selected;
                    let key_action = action.clone();
                    button
                        .cursor_pointer()
                        .when_some(focus, |b, f| b.track_focus(f))
                        .focus_visible_style(move |s| {
                            s.border(px(ring_w)).border_color(rgb(ring))
                        })
                        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                if let Some(state) =
                                    view.registry.borrow().sheets.get(&sheet).cloned()
                                {
                                    let mut state = state.borrow_mut();
                                    let selected = !state
                                        .toggles
                                        .get(&key_spec_id)
                                        .copied()
                                        .unwrap_or(key_selected);
                                    state.toggles.insert(key_spec_id.clone(), selected);
                                }
                                Self::send_action(&view.registry, sheet, &key_action);
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(state) = view.registry.borrow().sheets.get(&sheet).cloned() {
                                let mut state = state.borrow_mut();
                                let selected = !state
                                    .toggles
                                    .get(&spec.id)
                                    .copied()
                                    .unwrap_or(spec.selected);
                                state.toggles.insert(spec.id.clone(), selected);
                            }
                            Self::send_action(&view.registry, sheet, &action);
                            cx.notify();
                        }))
                });
        }
        let kind = if spec.default {
            KitButton::Primary
        } else if leading_destructive {
            KitButton::Destructive
        } else {
            KitButton::Neutral
        };
        let label = linux_copy(&spec.label);
        kit.button(
            format!("sheet-button-{}", spec.id),
            label,
            kind,
            None,
            None,
        )
        .debug_selector(|| format!("sheet-button-{}", spec.id))
        .min_w(px(76.))
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |button| {
            let key_toggle = spec.toggle;
            let key_spec_id = spec.id.clone();
            let key_selected = spec.selected;
            let key_action = action.clone();
            button
                .cursor_pointer()
                .when_some(focus, |b, f| b.track_focus(f))
                .focus_visible_style(move |s| s.border(px(ring_w)).border_color(rgb(ring)))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        if key_toggle
                            && let Some(state) = view.registry.borrow().sheets.get(&sheet).cloned()
                        {
                            let mut state = state.borrow_mut();
                            let selected = !state
                                .toggles
                                .get(&key_spec_id)
                                .copied()
                                .unwrap_or(key_selected);
                            state.toggles.insert(key_spec_id.clone(), selected);
                        }
                        Self::send_action(&view.registry, sheet, &key_action);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    if spec.toggle
                        && let Some(state) = view.registry.borrow().sheets.get(&sheet).cloned()
                    {
                        let mut state = state.borrow_mut();
                        let selected = !state
                            .toggles
                            .get(&spec.id)
                            .copied()
                            .unwrap_or(spec.selected);
                        state.toggles.insert(spec.id.clone(), selected);
                    }
                    Self::send_action(&view.registry, sheet, &action);
                    cx.notify();
                }))
        })
    }

    fn render_rows(
        &mut self,
        kit: &Kit,
        sheet: SheetId,
        state: &SheetState,
        layout: SheetLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for row in &state.blueprint.rows {
            match row {
                SheetRowSpec::Text(row) => {
                    let value = state.text.get(&row.id).cloned().unwrap_or_default();
                    let enabled = state.enabled.get(&row.id).copied().unwrap_or(row.enabled);
                    let field = self.ensure_field(
                        sheet,
                        &row.id,
                        &value,
                        row.secure,
                        enabled,
                        state.writes.get(&row.id).copied().unwrap_or(0),
                        window,
                        cx,
                    );
                    if enabled {
                        self.register_focus(&row.id, field.read(cx).focus.clone());
                    }
                    let well = self.field_well(field, enabled, window, cx);
                    let note = self.note_text(state, &row.id, row.note.as_ref());
                    rows.push(
                        div()
                            .relative()
                            .child(self.row_frame(
                                &row.id,
                                &row.label,
                                well.into_any_element(),
                                note,
                                layout,
                            ))
                            .into_any_element(),
                    );
                }
                SheetRowSpec::Number(row) => {
                    let value = state.text.get(&row.id).cloned().unwrap_or_default();
                    let enabled = state.enabled.get(&row.id).copied().unwrap_or(row.enabled);
                    let field = self.ensure_field(
                        sheet,
                        &row.id,
                        &value,
                        false,
                        enabled,
                        state.writes.get(&row.id).copied().unwrap_or(0),
                        window,
                        cx,
                    );
                    if enabled {
                        self.register_focus(&row.id, field.read(cx).focus.clone());
                    }
                    let well = self.field_well(field, enabled, window, cx);
                    let tokens = &self.tokens;
                    let control = div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(tokens.space.md))
                        .child(div().flex_1().min_w_0().child(well))
                        .when(!row.unit.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .w(px(tokens.metrics.control + tokens.space.xs))
                                    .text_role(tokens, Text::Caption)
                                    .text_color(rgb(tokens.colors.muted))
                                    .child(row.unit.clone()),
                            )
                        })
                        .into_any_element();
                    let note = self.note_text(state, &row.id, row.note.as_ref());
                    rows.push(
                        self.row_frame(&row.id, &row.label, control, note, layout)
                            .into_any_element(),
                    );
                }
                SheetRowSpec::Pair(row) => {
                    let first_value = state.text.get(&row.first.id).cloned().unwrap_or_default();
                    let second_value = state.text.get(&row.second.id).cloned().unwrap_or_default();
                    let enabled = state
                        .enabled
                        .get(&row.first.id)
                        .copied()
                        .unwrap_or(row.enabled);
                    let first = self.ensure_field(
                        sheet,
                        &row.first.id,
                        &first_value,
                        false,
                        enabled,
                        state.writes.get(&row.first.id).copied().unwrap_or(0),
                        window,
                        cx,
                    );
                    let second = self.ensure_field(
                        sheet,
                        &row.second.id,
                        &second_value,
                        false,
                        enabled,
                        state.writes.get(&row.second.id).copied().unwrap_or(0),
                        window,
                        cx,
                    );
                    if enabled {
                        self.register_focus(&row.first.id, first.read(cx).focus.clone());
                        self.register_focus(&row.second.id, second.read(cx).focus.clone());
                    }
                    let first_well = self.field_well(first, enabled, window, cx);
                    let second_well = self.field_well(second, enabled, window, cx);
                    let tokens = self.tokens.clone();
                    let mut pair = div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(tokens.space.sm))
                        .child(div().flex_1().min_w_0().child(first_well))
                        .child(
                            div()
                                .flex_none()
                                .text_role(&tokens, Text::Caption)
                                .text_color(rgb(tokens.colors.muted))
                                .child("×"),
                        )
                        .child(div().flex_1().min_w_0().child(second_well));
                    if let Some(button) = &row.trailing_button {
                        let enabled = state
                            .enabled
                            .get(&button.id)
                            .copied()
                            .unwrap_or(button.enabled);
                        let focus = if enabled {
                            let focus = self.control_focus(&button.id, cx);
                            self.register_focus(&button.id, focus.clone());
                            Some(focus)
                        } else {
                            None
                        };
                        pair = pair.child(
                            div()
                                .flex_none()
                                .w(px(tokens.metrics.control + tokens.space.xs))
                                .flex()
                                .justify_end()
                                .child(self.button_element(
                                    kit,
                                    sheet,
                                    button,
                                    enabled,
                                    focus.as_ref(),
                                    false,
                                    cx,
                                )),
                        );
                    } else if !row.unit.is_empty() {
                        pair = pair.child(
                            div()
                                .flex_none()
                                .w(px(tokens.metrics.control + tokens.space.xs))
                                .text_role(&tokens, Text::Caption)
                                .text_color(rgb(tokens.colors.muted))
                                .child(row.unit.clone()),
                        );
                    }
                    let note = self.note_text(state, &row.first.id, row.note.as_ref());
                    rows.push(
                        self.row_frame(
                            &row.first.id,
                            &row.label,
                            pair.into_any_element(),
                            note,
                            layout,
                        )
                        .into_any_element(),
                    );
                }
                SheetRowSpec::Editor(row) => {
                    let value = state.text.get(&row.id).cloned().unwrap_or_default();
                    let mark = state.marks.get(&row.id).copied();
                    let field = self.ensure_editor(
                        sheet,
                        &row.id,
                        &row.label,
                        &value,
                        row.lines,
                        state.writes.get(&row.id).copied().unwrap_or(0),
                        mark,
                        window,
                        cx,
                    );
                    self.register_focus(&row.id, field.read(cx).focus.clone());
                    let focused = field.read(cx).is_editing_in(window);
                    let tokens = &self.tokens;
                    let mut editor = div()
                        .id(format!("sheet-row-{}", row.id))
                        .debug_selector(|| format!("sheet-row-{}", row.id))
                        .w_full()
                        .py(px(tokens.space.sm))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .p(px(tokens.space.md))
                                .rounded(px(tokens.radius.md))
                                .bg(rgb(tokens.colors.field))
                                .shadow(if focused {
                                    editing_edge(tokens)
                                } else {
                                    well_edge(tokens)
                                })
                                .font_family(pm_design::MONO_FONT)
                                .child(field),
                        );
                    if let Some((note, note_rgb, reserve)) =
                        self.note_text(state, &row.id, row.note.as_ref())
                    {
                        let note = linux_copy(&note);
                        let reserved = reserve.as_deref().unwrap_or(&note);
                        let lines = reserved
                            .split('\n')
                            .map(|line| line.len().max(1).div_ceil(72))
                            .sum::<usize>() as f32;
                        editor = editor.child(
                            div()
                                .id(format!("sheet-note-{}", row.id))
                                .debug_selector(|| format!("sheet-note-{}", row.id))
                                .min_h(px(lines
                                    * self.tokens.typography.body
                                    * self.tokens.typography.dense_leading))
                                .pt(px(self.tokens.space.sm))
                                .text_role(&self.tokens, Text::Caption)
                                .text_color(rgb(note_rgb))
                                .child(note),
                        );
                    }
                    if let Some(help) = &row.help {
                        let help_rgb = match help.kind {
                            SheetNoteKind::Muted => self.tokens.colors.muted,
                            SheetNoteKind::Warning => self.tokens.colors.warning,
                            SheetNoteKind::Danger => self.tokens.colors.danger,
                        };
                        editor = editor.child(
                            div()
                                .id(format!("sheet-help-{}", row.id))
                                .debug_selector(|| format!("sheet-help-{}", row.id))
                                .pt(px(self.tokens.space.xs))
                                .text_role(&self.tokens, Text::Caption)
                                .text_color(rgb(help_rgb))
                                .child(linux_copy(&help.text)),
                        );
                    }
                    rows.push(div().relative().child(editor).into_any_element());
                }
                SheetRowSpec::Popup(row) => {
                    let selected = state.popups.get(&row.id).copied().unwrap_or(row.selected);
                    let enabled = state.enabled.get(&row.id).copied().unwrap_or(row.enabled);
                    let control = self.popup_control(
                        kit,
                        sheet,
                        &row.id,
                        &row.label,
                        &row.items,
                        selected,
                        enabled,
                        layout.value_column,
                        cx,
                    );
                    let note = self.note_text(state, &row.id, row.note.as_ref());
                    rows.push(
                        self.row_frame(&row.id, &row.label, control, note, layout)
                            .into_any_element(),
                    );
                }
                SheetRowSpec::Swatch(row) => {
                    let tokens = self.tokens.clone();
                    let tokens = &tokens;
                    let value = state
                        .swatches
                        .get(&row.id)
                        .cloned()
                        .unwrap_or_else(|| row.value.clone());
                    let enabled = state.enabled.get(&row.id).copied().unwrap_or(row.enabled);
                    let colour =
                        Color::parse_draft(&value, "Hex", 1.).unwrap_or(Color([0., 0., 0., 1.]));
                    let [hue, saturation, lightness] = colour.hsl();
                    let alpha = colour.0[3];
                    let swatch_id = row.id.clone();
                    let focus = if enabled {
                        let focus = self.control_focus(&row.id, cx);
                        self.register_focus(&row.id, focus.clone());
                        Some(focus)
                    } else {
                        None
                    };
                    let mut swatch = div()
                        .id(format!("sheet-swatch-{}", row.id))
                        .debug_selector(|| format!("sheet-swatch-{}", row.id))
                        .role(Role::Button)
                        .aria_label(row.label.clone())
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(tokens.space.md))
                        .h(px(tokens.metrics.control))
                        .px(px(tokens.space.sm))
                        .rounded(px(tokens.radius.sm))
                        .bg(rgb(tokens.colors.field))
                        .shadow(well_edge(tokens))
                        .when(!enabled, |d| d.opacity(0.45))
                        .child(
                            div()
                                .w(px(28.))
                                .h(px(18.))
                                .rounded(px(tokens.radius.xs))
                                .bg(hsla(hue / 360., saturation, lightness, alpha))
                                .shadow(well_edge(tokens)),
                        )
                        .child(
                            div()
                                .text_role(tokens, Text::Body)
                                .font_features(kit::tabular())
                                .text_color(rgb(tokens.colors.secondary))
                                .child(value.to_uppercase()),
                        )
                        .when(enabled, |swatch| {
                            let swatch = swatch
                                .cursor_pointer()
                                .hover_style(|s| s.bg(rgb(tokens.colors.hover)));
                            let swatch = if let Some(focus) = focus {
                                swatch.track_focus(&focus)
                            } else {
                                swatch
                            };
                            swatch.on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                view.open_colour(sheet, &swatch_id, window, cx);
                            }))
                        });
                    if self
                        .colour
                        .as_ref()
                        .is_some_and(|(open, _)| open == &row.id)
                        && let Some((_, slot)) = &self.colour
                    {
                        swatch = swatch.child(
                            div().absolute().top(px(tokens.metrics.control + tokens.space.xs)).left_0().child(
                                deferred(anchored().snap_to_window().child(slot.picker.clone()))
                                    .priority(4),
                            ),
                        );
                    }
                    let note = self.note_text(state, &row.id, row.note.as_ref());
                    rows.push(
                        self.row_frame(
                            &row.id,
                            &row.label,
                            swatch.into_any_element(),
                            note,
                            layout,
                        )
                        .into_any_element(),
                    );
                }
                SheetRowSpec::Choice(row) => {
                    let row_id = row.id.clone();
                    let row_label = linux_copy(&row.label);
                    let row_selected = row.selected;
                    let row_note = row.note.clone();
                    let selected = state.toggles.get(&row_id).copied().unwrap_or(row_selected);
                    let enabled = state.enabled.get(&row_id).copied().unwrap_or(row.enabled);
                    let choice_id = row_id.clone();
                    let action_id = row_id.clone();
                    let style = row.style;
                    let round = style == SheetChoiceStyle::Radio;
                    let tokens = &self.tokens;
                    let mark = if round {
                        kit.check(format!("sheet-choice-mark-{row_id}"), selected, true)
                            .into_any_element()
                    } else {
                        div()
                            .size(px(16.))
                            .rounded(px(tokens.radius.xs))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(selected, |d| {
                                d.bg(rgb(tokens.colors.accent))
                                    .child(checkmark_icon(12., tokens.colors.selected_text))
                            })
                            .when(!selected, |d| {
                                d.bg(rgb(tokens.colors.field)).shadow(well_edge(tokens))
                            })
                            .into_any_element()
                    };
                    let control = div()
                        .id(format!("sheet-choice-{row_id}"))
                        .debug_selector(|| format!("sheet-choice-{row_id}"))
                        .role(Role::CheckBox)
                        .aria_label(row_label.clone())
                        .h(px(self.tokens.metrics.control))
                        .flex()
                        .items_center()
                        .when(!enabled, |d| d.opacity(0.45))
                        .when(enabled, |control| {
                            control
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(state) =
                                        view.registry.borrow().sheets.get(&sheet).cloned()
                                    {
                                        let mut state = state.borrow_mut();
                                        let now = state
                                            .toggles
                                            .get(&choice_id)
                                            .copied()
                                            .unwrap_or(row_selected);
                                        let next = match style {
                                            SheetChoiceStyle::Radio => true,
                                            SheetChoiceStyle::Checkbox => !now,
                                        };
                                        state.toggles.insert(choice_id.clone(), next);
                                    }
                                    Self::send_action(&view.registry, sheet, &action_id);
                                    cx.notify();
                                }))
                        })
                        .child(mark)
                        .into_any_element();
                    let note = self.note_text(state, &row_id, row_note.as_ref());
                    rows.push(
                        self.row_frame(&row_id, &row_label, control, note, layout)
                            .into_any_element(),
                    );
                }
                SheetRowSpec::Heading(row) => {
                    rows.push(
                        div()
                            .pt(px(self.tokens.space.md))
                            .pb(px(self.tokens.space.xs))
                            .text_role(&self.tokens, Text::Label)
                            .text_color(rgb(self.tokens.colors.secondary))
                            .child(linux_copy(&row.title))
                            .into_any_element(),
                    );
                }
                SheetRowSpec::Button(_) => {}
            }
        }
        rows
    }
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

impl Render for SheetPresenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The appearance may have changed since the window opened.
        self.follow_tokens(pm_shell::scale(), cx);
        self.motion.frame(window);
        let Some((sheet, state)) = self.active() else {
            self.fields.clear();
            self.focus_handles.clear();
            self.focus_order.clear();
            self.active_sheet = None;
            self.popup = None;
            self.colour = None;
            return div().into_any_element();
        };
        if self.active_sheet != Some(sheet) {
            self.fields.clear();
            self.focus_handles.clear();
            self.focus_order.clear();
            self.active_sheet = Some(sheet);
            self.popup = None;
            self.colour = None;
        }
        self.focus_order.clear();
        let state = state.borrow().clone();
        let layout = SheetLayout::resolve(&self.tokens, state.blueprint.wide);
        let tokens = self.tokens.clone();
        let tokens = &tokens;
        let kit = Kit::new(tokens, &self.motion, Self::motion, window, cx);
        let width = layout.width as f32;
        let outer_radius = tokens.radius.xl;
        let card_radius = tokens.radius.lg;
        let rows = self
            .render_rows(&kit, sheet, &state, layout, window, cx)
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                if index == 0 {
                    row
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .child(kit.separator())
                        .child(row)
                        .into_any_element()
                }
            })
            .collect::<Vec<_>>();
        if !state.first_focused
            && let Some(first) = state.first.as_ref()
            && let Some(slot) = self.fields.get(first)
        {
            let focus = slot.field.read(cx).focus.clone();
            if let Some(active) = self.registry.borrow().sheets.get(&sheet).cloned() {
                let mut active = active.borrow_mut();
                if active.return_focus.is_none() {
                    active.return_focus = window.focused(cx);
                }
                active.first_focused = true;
            }
            window.focus(&focus, cx);
        }
        let footer_leading = state
            .blueprint
            .footer_leading
            .as_deref()
            .and_then(|id| state.blueprint.button(id))
            .map(|button| {
                let enabled = state
                    .enabled
                    .get(&button.id)
                    .copied()
                    .unwrap_or(button.enabled);
                let focus = if enabled {
                    let focus = self.control_focus(&button.id, cx);
                    self.register_focus(&button.id, focus.clone());
                    Some(focus)
                } else {
                    None
                };
                self.button_element(&kit, sheet, button, enabled, focus.as_ref(), true, cx)
                    .into_any_element()
            });
        // Keep non-default buttons in authored order and guarantee the default
        // primary button sits at the far right.
        let mut footer_specs: Vec<_> = state
            .blueprint
            .footer
            .iter()
            .filter_map(|id| state.blueprint.button(id))
            .collect();
        footer_specs.sort_by_key(|b| b.default);
        let footer_buttons = footer_specs
            .into_iter()
            .map(|button| {
                let enabled = state
                    .enabled
                    .get(&button.id)
                    .copied()
                    .unwrap_or(button.enabled);
                let focus = if enabled {
                    let focus = self.control_focus(&button.id, cx);
                    self.register_focus(&button.id, focus.clone());
                    Some(focus)
                } else {
                    None
                };
                self.button_element(&kit, sheet, button, enabled, focus.as_ref(), false, cx)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let footer_note = state
            .blueprint
            .footer
            .iter()
            .find_map(|id| state.descriptions.get(id))
            .cloned();
        let key_actions = state.key_actions();
        let cancel_action = state.cancel_button();
        let registry = self.registry.clone();
        let viewport_h = f32::from(window.viewport_size().height);
        let top_offset = if viewport_h > 0. {
            (viewport_h * 0.12).clamp(64., 140.)
        } else {
            88.
        };
        let max_height = if viewport_h > 0. {
            (viewport_h - top_offset - tokens.space.xxl).max(280.)
        } else {
            560.
        };
        div()
            .id("linux-modal-layer")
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
                    .id("linux-sheet")
                    .debug_selector(|| "linux-sheet".into())
                    .role(Role::Dialog)
                    .aria_label(state.blueprint.title.clone())
                    .w(px(width))
                    .max_w(relative(0.92))
                    .max_h(px(max_height))
                    .flex()
                    .flex_col()
                    .p(px(tokens.metrics.sheet_inset))
                    .corner(tokens, outer_radius)
                    .bg(rgb(tokens.colors.floating))
                    .text_color(rgb(tokens.colors.text))
                    .text_role(tokens, Text::Body)
                    .font_family(pm_design::TEXT_FONT)
                    .elevated(tokens, Elevation::Sheet)
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "tab" {
                            cx.stop_propagation();
                            view.focus_tab(event.keystroke.modifiers.shift, window, cx);
                            return;
                        }
                        let command = match event.keystroke.key.as_str() {
                            "enter" => Some(SheetKeyCommand::Submit),
                            "escape" => Some(SheetKeyCommand::Cancel),
                            _ => None,
                        };
                        let action = command.and_then(|command| {
                            sheet_key_action(key_actions.as_ref(), command).or_else(|| {
                                (command == SheetKeyCommand::Cancel)
                                    .then_some(cancel_action.as_deref())
                                    .flatten()
                            })
                        });
                        if let Some(action) = action {
                            cx.stop_propagation();
                            Self::send_key_action(&registry, sheet, action);
                        }
                    }))
                    .child(
                        div()
                            .px(px(tokens.space.lg))
                            .text_role(tokens, Text::Heading)
                            .text_color(rgb(tokens.colors.text))
                            .child(linux_copy(&state.blueprint.title)),
                    )
                    .when_some(state.blueprint.line.clone(), |sheet, line| {
                        sheet.child(
                            div()
                                .px(px(tokens.space.lg))
                                .mt(px(tokens.space.xs))
                                .text_role(tokens, Text::Reading)
                                .text_color(rgb(tokens.colors.secondary))
                                .child(linux_copy(&line)),
                        )
                    })
                    .child(
                        div()
                            .id("linux-sheet-body")
                            .mt(px(tokens.space.lg))
                            .min_h_0()
                            .flex_shrink_1()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .corner(tokens, card_radius)
                            .bg(ink(tokens.colors.text, tokens.translucency.hover))
                            .px(px(tokens.space.lg))
                            .py(px(tokens.space.xs))
                            .children(rows),
                    )
                    .when_some(state.blueprint.warning.clone(), |sheet, warning| {
                        sheet.child(
                            div()
                                .px(px(tokens.space.lg))
                                .mt(px(tokens.space.md))
                                .text_role(tokens, Text::Body)
                                .text_color(rgb(tokens.colors.warning))
                                .child(linux_copy(&warning)),
                        )
                    })
                    .when_some(footer_note, |sheet, (text, rgb)| {
                        sheet.child(
                            div()
                                .px(px(tokens.space.lg))
                                .mt(px(tokens.space.md))
                                .text_role(tokens, Text::Body)
                                .text_color(gpui::rgb(rgb))
                                .child(linux_copy(&text)),
                        )
                    })
                    .child(
                        div()
                            .mt(px(tokens.space.xl))
                            .flex()
                            .items_center()
                            .gap(px(tokens.space.md))
                            .children(footer_leading)
                            .child(div().flex_1())
                            .children(footer_buttons),
                    ),
            )
            .child(kit.settle())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{EmbeddedModalHost, FieldEdit, LinuxSheetHost, SheetPresenter};
    use crate::seams::modal::{ModalHost, ModalPlacement};
    use crate::seams::sheet::{SheetError, SheetHost, SheetKeyCommand, sheet_key_action};
    use crate::seams::window::WindowRef;
    use crate::surfaces::new_project::{self, default_format};
    use gpui::prelude::FluentBuilder as _;
    use gpui::{
        AppContext as _, Bounds, Context, Entity, EntityInputHandler, FocusHandle, InputEvent as _,
        InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke, ParentElement, Pixels,
        Render, Styled, VisualTestContext, Window, div, px, size,
    };

    struct Root {
        presenter: Entity<SheetPresenter>,
    }
    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.presenter.clone())
        }
    }

    struct HostedRoot(LinuxSheetHost);

    impl Render for HostedRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .relative()
                .when_some(self.0.modal_element(), |root, modal| root.child(modal))
        }
    }

    fn repaint(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    fn bounds(vcx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
        vcx.debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} was not painted"))
    }

    #[gpui::test]
    fn the_embedded_modal_host_tracks_owner_active_modals(cx: &mut gpui::TestAppContext) {
        let owner = WindowRef::new(11);
        let other = WindowRef::new(12);
        let registry = std::rc::Rc::new(std::cell::RefCell::new(super::SheetRegistry::default()));
        let mut host = EmbeddedModalHost::new(registry.clone());
        let modal = host.reserve(ModalPlacement::Sheet(owner.clone()));
        assert_eq!(host.active(&owner), None);
        cx.update(|cx| {
            host.present(modal, std::rc::Rc::new(|| div().into_any_element()), cx);
        });
        assert_eq!(host.active(&owner), Some(modal));
        assert_eq!(host.active(&other), None);
        assert!(registry.borrow().modal_content.contains_key(&modal));
        cx.update(|cx| {
            host.update(modal, std::rc::Rc::new(|| div().into_any_element()), cx);
        });
        assert_eq!(host.active(&owner), Some(modal));
        cx.update(|cx| host.dismiss(modal, cx));
        assert_eq!(host.active(&owner), None);
        assert!(!registry.borrow().modal_content.contains_key(&modal));
    }

    #[gpui::test]
    fn modal_elements_are_scoped_to_their_owner_window(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let host = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            let owner = WindowRef::new(31);
            let other = WindowRef::new(32);
            let mut modal = host.modal();
            let id = modal.reserve(ModalPlacement::Sheet(owner.clone()));
            modal.present(id, std::rc::Rc::new(|| div().into_any_element()), cx);
            assert!(host.modal_element_for(&owner).is_some());
            assert!(host.modal_element_for(&other).is_none());
            assert!(host.has_active_modal_for(&owner));
            assert!(!host.has_active_modal_for(&other));
        });
    }

    #[gpui::test]
    fn closing_a_sheet_dismisses_its_own_modal_not_the_visible_one(cx: &mut gpui::TestAppContext) {
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let blueprint = new_project::blueprint(&form);
        cx.update(|cx| {
            let mut host = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            let owner = WindowRef::new(18);
            let open = host
                .open_blueprint(&owner, blueprint, Some("name"))
                .unwrap();
            let sheet_modal = host.registry.borrow().sheet_modals[&open.id];
            let mut modal = host.modal();
            let foreign = modal.reserve(ModalPlacement::Sheet(owner.clone()));
            modal.present(foreign, std::rc::Rc::new(|| div().into_any_element()), cx);
            assert_eq!(modal.active(&owner), Some(foreign));

            host.close(open.id);

            assert_eq!(modal.active(&owner), Some(foreign));
            assert!(
                !host
                    .registry
                    .borrow()
                    .modal_content
                    .contains_key(&sheet_modal)
            );
            assert!(host.registry.borrow().modal_content.contains_key(&foreign));
        });
    }

    #[gpui::test]
    fn the_linux_sheet_host_guards_owners_and_opens_editor_rows(cx: &mut gpui::TestAppContext) {
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let blueprint = new_project::blueprint(&form);
        cx.update(|cx| {
            let mut host = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            let owner = WindowRef::new(17);
            let open = host
                .open_blueprint(&owner, blueprint.clone(), Some("name"))
                .unwrap();
            assert!(matches!(
                host.open_blueprint(&owner, blueprint.clone(), Some("name")),
                Err(SheetError::OwnerBusy)
            ));
            assert_eq!(host.registry.borrow().modal_content.len(), 1);
            let keys = host.state(open.id).unwrap().borrow().key_actions().unwrap();
            assert_eq!(
                sheet_key_action(Some(&keys), SheetKeyCommand::Submit),
                Some("create")
            );
            assert_eq!(
                sheet_key_action(Some(&keys), SheetKeyCommand::Cancel),
                Some("cancel")
            );
            host.close(open.id);
            assert!(host.registry.borrow().modal_content.is_empty());
            let mut with_editor = blueprint;
            with_editor.rows.insert(
                0,
                crate::seams::sheet::SheetRowSpec::Editor(crate::seams::sheet::SheetEditorRow {
                    id: "editor".into(),
                    label: "Editor".into(),
                    value: "one\ntwo".into(),
                    lines: 3,
                    edit: crate::seams::sheet::EditPolicy::CONTINUOUS,
                    note: None,
                    help: None,
                }),
            );
            let editor = host.open_blueprint(&owner, with_editor, None).unwrap();
            assert_eq!(host.text(editor.id, "editor"), "one\ntwo");
            host.close(editor.id);
        });
    }

    #[gpui::test]
    fn a_multiline_editor_row_edits_commits_and_marks_through_the_host(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let blueprint = crate::seams::sheet::SheetBlueprint {
            title: "Expression".into(),
            line: None,
            warning: None,
            wide: true,
            rows: vec![
                crate::seams::sheet::SheetRowSpec::Editor(crate::seams::sheet::SheetEditorRow {
                    id: "expression".into(),
                    label: "Expression".into(),
                    value: "value".into(),
                    lines: 7,
                    edit: crate::seams::sheet::EditPolicy::CONTINUOUS,
                    note: None,
                    help: None,
                }),
                crate::seams::sheet::SheetRowSpec::Button(
                    crate::seams::sheet::SheetButtonSpec::action("cancel", "Cancel", false, true),
                ),
                crate::seams::sheet::SheetRowSpec::Button(
                    crate::seams::sheet::SheetButtonSpec::action("apply", "Apply", true, false),
                ),
            ],
            footer: vec!["cancel".into(), "apply".into()],
            footer_leading: None,
            sheet_keys: false,
        };
        let mut host = cx.update(|cx| LinuxSheetHost::new(pm_shell::scale().clone(), cx));
        let open = host
            .open_blueprint(&WindowRef::new(22), blueprint, Some("expression"))
            .unwrap();
        let sheet = open.id;
        let events = open.events.clone();
        let presenter = host.presenter();
        let probe = presenter.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| Root { presenter });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        bounds(&mut vcx, "sheet-row-expression");
        let field = probe.read_with(&vcx, |presenter, _| {
            presenter.fields.get("expression").unwrap().field.clone()
        });
        let initial_len = field.read_with(&vcx, |field, _| field.editing_text().len());
        vcx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..initial_len), "line one\nline two", window, cx);
            });
        });
        repaint(&mut vcx);
        assert_eq!(host.text(sheet, "expression"), "line one\nline two");
        assert!(matches!(
            events.try_recv(),
            Ok(crate::seams::sheet::SheetEvent::Changed { id, value })
                if id == "expression" && value == "line one\nline two"
        ));

        host.mark(
            sheet,
            "expression",
            Some(5),
            pm_shell::scale().colors.danger,
        );
        repaint(&mut vcx);
        assert_eq!(
            host.mark_state(sheet, "expression"),
            Some((Some(5), pm_shell::scale().colors.danger))
        );

        // A change of appearance reaches a field the open sheet already has.
        let light = pm_design::Tokens::new(pm_design::Scheme::Light, Default::default());
        vcx.update(|_, cx| probe.update(cx, |presenter, cx| presenter.follow_tokens(&light, cx)));
        field.read_with(&vcx, |field, _| {
            assert_eq!(field.tokens, light);
            assert_eq!(field.editing_text(), "line one\nline two");
        });

        vcx.update(|_, cx| {
            field.update(cx, |field, cx| field.commit(cx));
        });
        vcx.run_until_parked();
        assert!(matches!(
            events.try_recv(),
            Ok(crate::seams::sheet::SheetEvent::Committed { id, value })
                if id == "expression" && value == "line one\nline two"
        ));

        // A reverted numeric edit refreshes the hosted draft without closing
        // the sheet; only Escape is cancellation.
        vcx.update(|_, cx| {
            probe.update(cx, |presenter, cx| {
                presenter.field_event(
                    sheet,
                    "expression".into(),
                    &FieldEdit::Revert("restored".into()),
                    cx,
                );
            });
        });
        assert_eq!(host.text(sheet, "expression"), "restored");
        assert!(events.try_recv().is_err());

        // Escape is the sheet cancel button even when Enter is not a sheet
        // submit key (the multiline editor uses Enter for a newline).
        vcx.update(|_, cx| {
            probe.update(cx, |presenter, cx| {
                presenter.field_event(sheet, "expression".into(), &FieldEdit::Cancel, cx);
            });
        });
        assert!(matches!(
            events.try_recv(),
            Ok(crate::seams::sheet::SheetEvent::Action(action)) if action == "cancel"
        ));
        host.close(sheet);
    }

    #[gpui::test]
    fn input_repaints_do_not_consume_an_end_editing_commit(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let (host, events) = cx.update(|cx| {
            let mut host = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            let open = host
                .open_blueprint(
                    &WindowRef::new(19),
                    new_project::blueprint(&form),
                    Some("name"),
                )
                .unwrap();
            let events = open.events.clone();
            (host, events)
        });
        let presenter = host.presenter();
        let (_root, vcx) = cx.add_window_view(move |_, _| Root { presenter });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        let field = host.presenter().read_with(&vcx, |presenter, _| {
            presenter.fields.get("width").unwrap().field.clone()
        });
        vcx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..4), "960", window, cx);
            });
        });
        repaint(&mut vcx);
        assert_eq!(host.text(open_sheet_id(&host), "width"), "960");
        vcx.update(|_, cx| {
            field.update(cx, |field, cx| field.commit(cx));
        });
        vcx.run_until_parked();
        assert!(matches!(
            events.try_recv(),
            Ok(crate::seams::sheet::SheetEvent::Committed { id, value })
                if id == "width" && value == "960"
        ));
    }

    #[gpui::test]
    fn the_modal_slot_renders_the_presented_sheet(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let mut host = cx.update(|cx| LinuxSheetHost::new(pm_shell::scale().clone(), cx));
        host.open_blueprint(
            &WindowRef::new(20),
            new_project::blueprint(&form),
            Some("name"),
        )
        .unwrap();
        let (_root, vcx) = cx.add_window_view(move |_, _| HostedRoot(host));
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        bounds(&mut vcx, "linux-sheet");
        bounds(&mut vcx, "sheet-row-name");
    }

    #[gpui::test]
    fn reopening_rebuilds_fields_for_the_new_sheet(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let seed_name = form.name.clone();
        let blueprint = new_project::blueprint(&form);
        let mut host = cx.update(|cx| LinuxSheetHost::new(pm_shell::scale().clone(), cx));
        let first = host
            .open_blueprint(&WindowRef::new(21), blueprint.clone(), Some("name"))
            .unwrap();
        let presenter = host.presenter();
        let probe = presenter.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| Root { presenter });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        let first_field = probe.read_with(&vcx, |presenter, _| {
            presenter.fields.get("name").unwrap().field.clone()
        });
        let initial_len = probe.read_with(&vcx, |presenter, cx| {
            presenter
                .fields
                .get("name")
                .unwrap()
                .field
                .read(cx)
                .editing_text()
                .len()
        });
        vcx.update(|window, cx| {
            first_field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..initial_len), "Draft", window, cx);
            });
        });
        repaint(&mut vcx);
        assert_eq!(host.text(first.id, "name"), "Draft");

        host.close(first.id);
        let second = host
            .open_blueprint(&WindowRef::new(21), blueprint, Some("name"))
            .unwrap();
        repaint(&mut vcx);
        let second_field = probe.read_with(&vcx, |presenter, _| {
            presenter.fields.get("name").unwrap().field.clone()
        });
        assert_ne!(first_field.entity_id(), second_field.entity_id());
        let visible = second_field.read_with(&vcx, |field, _| field.editing_text());
        assert_eq!(visible, seed_name);
        host.close(second.id);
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
        presenter: Entity<SheetPresenter>,
    }

    impl Render for PriorRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(self.prior.clone())
                .child(self.presenter.clone())
        }
    }

    #[gpui::test]
    fn the_sheet_captures_the_owner_focus_it_should_restore(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let mut host = cx.update(|cx| LinuxSheetHost::new(pm_shell::scale().clone(), cx));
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

        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let open = host
            .open_blueprint(
                &WindowRef::new(24),
                new_project::blueprint(&form),
                Some("name"),
            )
            .unwrap();
        repaint(&mut vcx);
        assert_eq!(host.return_focus(open.id), Some(prior_focus));
        host.close(open.id);
    }

    #[gpui::test]
    fn tab_cycles_within_the_sheet(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let form = new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        let mut host = cx.update(|cx| LinuxSheetHost::new(pm_shell::scale().clone(), cx));
        let open = host
            .open_blueprint(
                &WindowRef::new(22),
                new_project::blueprint(&form),
                Some("name"),
            )
            .unwrap();
        let presenter = host.presenter();
        let probe = presenter.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| Root { presenter });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        let press = |vcx: &mut VisualTestContext, keystroke: &str| {
            vcx.update(|window, cx| {
                window.dispatch_event(
                    KeyDownEvent {
                        keystroke: Keystroke::parse(keystroke).unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    }
                    .to_platform_input(),
                    cx,
                );
            });
        };
        press(&mut vcx, "tab");
        repaint(&mut vcx);
        vcx.update(|window, cx| {
            let presenter = probe.read(cx);
            let resolution = presenter.focus_handles.get("resolution").unwrap();
            assert!(resolution.is_focused(window), "Tab reaches the popup");
        });
        press(&mut vcx, "shift-tab");
        repaint(&mut vcx);
        vcx.update(|window, cx| {
            let presenter = probe.read(cx);
            let name = &presenter.fields.get("name").unwrap().field.read(cx).focus;
            assert!(name.is_focused(window), "Shift-Tab returns to the name");
        });
        host.close(open.id);
    }

    fn open_sheet_id(host: &LinuxSheetHost) -> crate::seams::sheet::SheetId {
        *host.registry.borrow().sheets.keys().next().unwrap()
    }

    #[gpui::test]
    fn new_project_rows_notes_and_footer_layout_are_present(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let mut form =
            new_project::NewProjectForm::new("owner".into(), None, &default_format(), &[]);
        form.width = "1".into();
        let blueprint = new_project::blueprint(&form);
        let presenter = cx.update(|cx| {
            let mut host = LinuxSheetHost::new(pm_shell::scale().clone(), cx);
            host.open_blueprint(&WindowRef::new(7), blueprint, Some("name"))
                .expect("new project rows are supported");
            host.presenter()
        });
        let probe = presenter.clone();
        let (_root, vcx) = cx.add_window_view(move |_, _| Root { presenter });
        let mut vcx = vcx.clone();
        vcx.update(|window, _| window.activate());
        vcx.simulate_resize(size(px(800.), px(640.)));
        repaint(&mut vcx);
        assert!(probe.read_with(&vcx, |presenter, _| presenter.active().is_some()));
        assert!(vcx.update(|window, cx| {
            probe
                .read(cx)
                .fields
                .get("name")
                .unwrap()
                .field
                .read(cx)
                .focus
                .is_focused(window)
        }));

        for id in [
            "linux-sheet",
            "sheet-row-name",
            "sheet-popup-resolution",
            "sheet-row-width",
            "sheet-button-link",
            "sheet-row-fps",
            "sheet-row-duration",
            "sheet-swatch-background",
            "sheet-button-cancel",
            "sheet-button-create",
        ] {
            bounds(&mut vcx, id);
        }
        let note = bounds(&mut vcx, "sheet-note-width");
        assert!(
            note.size.height >= px(pm_shell::scale().typography.body),
            "validation notes reserve their own vertical space: {note:?}"
        );
        let cancel = bounds(&mut vcx, "sheet-button-cancel");
        let create = bounds(&mut vcx, "sheet-button-create");
        assert!(
            cancel.origin.x < create.origin.x,
            "footer order is Cancel then Create: {cancel:?} {create:?}"
        );
        assert!(
            (f32::from(cancel.origin.y) - f32::from(create.origin.y)).abs() < 1.,
            "footer buttons share a row: {cancel:?} {create:?}"
        );
        let name = bounds(&mut vcx, "sheet-row-name");
        let width = bounds(&mut vcx, "sheet-row-width");
        let fps = bounds(&mut vcx, "sheet-row-fps");
        let duration = bounds(&mut vcx, "sheet-row-duration");
        assert!(name.origin.y < width.origin.y);
        assert!(width.origin.y < fps.origin.y);
        assert!(fps.origin.y < duration.origin.y);
    }
}

/// A controller-owned form whose actions are consumed by the shared desktop
/// workflow. Keep only a weak host so closing the window ends the receiver.
pub(crate) struct ActionSheet {
    host: std::rc::Weak<std::cell::RefCell<LinuxSheetHost>>,
    app: gpui::AsyncApp,
    id: SheetId,
    pub actions: async_channel::Receiver<String>,
}

impl ActionSheet {
    pub fn present(
        controller: &mut crate::session::Controller,
        surface: crate::surfaces::dialog_model::Surface,
        cx: &mut gpui::Context<crate::session::Controller>,
    ) -> Option<Self> {
        let owner = crate::seams::window::WindowRef::new(controller.shell_window_id(cx));
        let host = &controller.compile_sheet_host;
        let result = host.borrow_mut().open_surface(&owner, surface, None);
        let open = match result {
            Ok(open) => open,
            Err(error) => {
                controller.note(error.to_string(), cx);
                return None;
            }
        };
        host.borrow().notify(cx);
        cx.notify();
        let (tx, actions) = async_channel::unbounded();
        cx.spawn(async move |_, _| {
            while let Ok(event) = open.events.recv().await {
                let action = match event {
                    SheetEvent::Action(action) => action,
                    SheetEvent::Cancelled => "cancel".into(),
                    _ => continue,
                };
                if tx.try_send(action).is_err() {
                    break;
                }
            }
        }).detach();
        Some(Self { host: std::rc::Rc::downgrade(host), app: cx.to_async(), id: open.id, actions })
    }

    pub fn text(&self, id: &str) -> Option<String> {
        Some(self.host.upgrade()?.borrow().text(self.id, id))
    }

    pub fn popup(&self, id: &str) -> Option<usize> {
        self.host.upgrade()?.borrow().popup(self.id, id)
    }

    fn change(&self, change: impl FnOnce(&mut LinuxSheetHost)) {
        if let Some(host) = self.host.upgrade() {
            change(&mut host.borrow_mut());
            self.app.clone().update(|cx| host.borrow().notify(cx));
        }
    }

    pub fn close(&self) {
        self.change(|host| host.close(self.id));
    }

    pub fn enable(&self, id: &str, enabled: bool) {
        self.change(|host| host.enable(self.id, id, enabled));
    }

    pub fn describe(&self, id: &str, text: &str, color: u32) {
        self.change(|host| host.describe(self.id, id, text, color));
    }
}
