//! Real AppKit sheets for app surfaces. Controls only enqueue their stable ids;
//! the caller reads values and validates on its own turn, so no control callback
//! ever does work. One presenter serves every form on the sheet_layout recipe.
use crate::dialogs::sheet_layout::native::Sheet;
use crate::seams::sheet::{
    EditPolicy, OpenSheetHandle, SheetBlueprint, SheetChoiceStyle, SheetError, SheetEvent,
    SheetEventAdapter, SheetHost, SheetId, SheetKeyCommand, SheetNoteKind, SheetRowNote,
    SheetRowSpec, sheet_key_action, surface_blueprint,
};
use crate::seams::window::WindowRef;
use crate::surfaces::dialog_model::{NativePiece, Surface};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSButtonType, NSColorWell, NSControl, NSControlTextEditingDelegate,
    NSEventModifierFlags, NSImage, NSPopUpButton, NSTextDelegate, NSTextField, NSTextFieldDelegate,
    NSTextView, NSTextViewDelegate, NSUserInterfaceItemIdentification, NSWindow,
};
use objc2_foundation::{NSNotification, NSRect, NSString};
use std::{cell::RefCell, collections::BTreeMap};

pub struct TargetState {
    legacy: async_channel::Sender<String>,
    events: Option<async_channel::Sender<SheetEvent>>,
    edit_policies: BTreeMap<String, EditPolicy>,
    adapter: RefCell<SheetEventAdapter>,
    sheet_keys: RefCell<Option<(String, String)>>,
}
impl TargetState {
    fn send_event(&self, event: SheetEvent) {
        if let Some(events) = &self.events {
            let _ = events.try_send(event);
        }
    }
}

fn control_edit(notification: &NSNotification) -> Option<(String, String)> {
    let control = notification.object()?.downcast::<NSControl>().ok()?;
    let id = control.identifier()?.to_string();
    Some((id, control.stringValue().to_string()))
}

fn text_edit(notification: &NSNotification) -> Option<(String, String)> {
    let view = notification.object()?.downcast::<NSTextView>().ok()?;
    let id = view.identifier()?.to_string();
    Some((id, view.string().to_string()))
}
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMSheetTarget"]
    #[ivars = TargetState]
    struct Target;
    unsafe impl NSObjectProtocol for Target {}
    unsafe impl NSControlTextEditingDelegate for Target {
        #[unsafe(method(controlTextDidBeginEditing:))]
        fn begin_editing(&self, _: &NSNotification) {
            self.ivars().adapter.borrow_mut().begin_edit();
        }
        #[unsafe(method(controlTextDidChange:))]
        fn changed(&self, notification: &NSNotification) {
            if let Some((id, value)) = control_edit(notification) {
                let state = self.ivars();
                let _ = state.legacy.try_send(format!("changed:{id}"));
                let policy = state
                    .edit_policies
                    .get(&id)
                    .copied()
                    .unwrap_or(EditPolicy::CONTINUOUS);
                if let Some(event) = state.adapter.borrow_mut().changed(&id, value, policy) {
                    state.send_event(event);
                }
            }
        }
        #[unsafe(method(controlTextDidEndEditing:))]
        fn end_editing(&self, notification: &NSNotification) {
            if let Some((id, value)) = control_edit(notification) {
                let state = self.ivars();
                if let Some(event) = state.adapter.borrow_mut().committed(&id, value) {
                    state.send_event(event);
                }
            }
        }
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn command(&self, _: &NSControl, _: &NSTextView, selector: Sel) -> bool {
            let action = {
                let keys = self.ivars().sheet_keys.borrow();
                if selector == sel!(insertNewline:) {
                    sheet_key_action(keys.as_ref(), SheetKeyCommand::Submit).map(str::to_owned)
                } else if selector == sel!(cancelOperation:) {
                    sheet_key_action(keys.as_ref(), SheetKeyCommand::Cancel).map(str::to_owned)
                } else {
                    None
                }
            };
            let handled = action.is_some();
            if let Some(action) = action {
                let _ = self.ivars().legacy.try_send(action.clone());
                self.ivars().send_event(SheetEvent::Action(action));
            }
            handled
        }
    }
    unsafe impl NSTextFieldDelegate for Target {}
    unsafe impl NSTextDelegate for Target {
        #[unsafe(method(textDidBeginEditing:))]
        fn text_begin_editing(&self, _: &NSNotification) {
            self.ivars().adapter.borrow_mut().begin_edit();
        }
        #[unsafe(method(textDidChange:))]
        fn text_changed(&self, notification: &NSNotification) {
            if let Some((id, value)) = text_edit(notification) {
                let state = self.ivars();
                let _ = state.legacy.try_send(format!("changed:{id}"));
                let policy = state
                    .edit_policies
                    .get(&id)
                    .copied()
                    .unwrap_or(EditPolicy::CONTINUOUS);
                if let Some(event) = state.adapter.borrow_mut().changed(&id, value, policy) {
                    state.send_event(event);
                }
            }
        }
        #[unsafe(method(textDidEndEditing:))]
        fn text_end_editing(&self, notification: &NSNotification) {
            if let Some((id, value)) = text_edit(notification) {
                let state = self.ivars();
                if let Some(event) = state.adapter.borrow_mut().committed(&id, value) {
                    state.send_event(event);
                }
            }
        }
    }
    unsafe impl NSTextViewDelegate for Target {}
    impl Target {
        #[unsafe(method(control:))]
        fn control(&self, sender: &NSControl) {
            if let Some(id) = sender.identifier() {
                let id = id.to_string();
                let state = self.ivars();
                let _ = state.legacy.try_send(id.clone());
                let editable = state.edit_policies.contains_key(&id);
                let value = sender.stringValue().to_string();
                if let Some(event) = state.adapter.borrow_mut().action(&id, value, editable) {
                    state.send_event(event);
                }
            }
        }
    }
);
pub type SheetParts = (Sheet, BTreeMap<String, Retained<NSTextField>>);

/// A presented sheet, its target and its stream of control ids.
pub struct OpenSheet {
    pub sheet: Sheet,
    owner: Retained<NSWindow>,
    target: Retained<Target>,
    /// What each colour well showed when the sheet opened.
    seeded: BTreeMap<String, String>,
    /// Each field's description line, which can change while the sheet is open.
    descriptions: BTreeMap<String, Retained<NSTextField>>,
    pub actions: async_channel::Receiver<String>,
    /// Typed contract events. The legacy `actions` stream remains bit-for-bit
    /// for existing macOS callers during the mechanical adapter extraction.
    pub events: async_channel::Receiver<SheetEvent>,
}
impl OpenSheet {
    pub fn present(parts: SheetParts, owner: &NSWindow, first: Option<&str>) -> Self {
        Self::present_inner(parts, owner, first, false)
    }
    /// Presents the sheet with a live typed-event stream. Plain `present`
    /// keeps legacy-only callers from accumulating contract events they never
    /// drain (some of those sheets edit secrets).
    pub(crate) fn present_typed(parts: SheetParts, owner: &NSWindow, first: Option<&str>) -> Self {
        Self::present_inner(parts, owner, first, true)
    }
    fn present_inner(
        (sheet, descriptions): SheetParts,
        owner: &NSWindow,
        first: Option<&str>,
        typed_events: bool,
    ) -> Self {
        let mtm = MainThreadMarker::new().unwrap();
        let (legacy, actions) = async_channel::unbounded();
        let (events_tx, events) = async_channel::unbounded();
        let events_tx = typed_events.then_some(events_tx);
        let cancelled_legacy = legacy.clone();
        let cancelled_events = events_tx.clone();
        let edit_policies = sheet.edit_policies.clone();
        let target: Retained<Target> = unsafe {
            msg_send![
                super(Target::alloc(mtm).set_ivars(TargetState {
                    legacy,
                    events: events_tx,
                    edit_policies,
                    adapter: RefCell::new(SheetEventAdapter::default()),
                    sheet_keys: RefCell::new(None),
                })),
                init
            ]
        };
        unsafe {
            sheet.bind(target.as_ref() as &AnyObject, sel!(control:));
        }
        for field in sheet.fields.values() {
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
        }
        for editor in sheet.editors.values() {
            editor.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        }
        // Never begun (held, then dropped): the loop hears Cancel.
        sheet.present(owner, first, move || {
            let _ = cancelled_legacy.try_send("cancel".into());
            if let Some(cancelled) = cancelled_events {
                let _ = cancelled.try_send(SheetEvent::Cancelled);
            }
        });
        let seeded = sheet
            .controls
            .iter()
            .filter_map(|(id, control)| Some((id.clone(), well_colour(control)?)))
            .collect();
        Self {
            sheet,
            owner: owner.into(),
            target,
            seeded,
            descriptions,
            actions,
            events,
        }
    }
    /// Sends the sheet's legacy Return/Escape actions (`apply`/`cancel`) from
    /// its text editor.
    pub fn use_sheet_keys(&self) {
        self.use_sheet_key_actions("apply", "cancel");
    }
    /// Sends configured default/cancel action ids for Return/Escape in a text editor.
    fn use_sheet_key_actions(&self, submit: &str, cancel: &str) {
        *self.target.ivars().sheet_keys.borrow_mut() = Some((submit.to_owned(), cancel.to_owned()));
    }

    /// Rewrites a field's description line (its reserved height stays).
    pub fn describe(&self, id: &str, text: &str, rgb: u32) {
        if let Some(label) = self.descriptions.get(id) {
            label.setStringValue(&NSString::from_str(text));
            label.setTextColor(Some(&crate::dialogs::sheet_layout::native::colour(rgb)));
        }
    }
    /// Underlines the character at `offset` (UTF-16 code units) of a
    /// multi-line editor in `rgb`: where a parser stopped. `None` clears it.
    pub fn mark(&self, id: &str, offset: Option<usize>, rgb: u32) {
        use objc2_app_kit::{NSUnderlineColorAttributeName, NSUnderlineStyleAttributeName};
        use objc2_foundation::{NSNumber, NSRange};
        let Some(editor) = self.sheet.editors.get(id) else {
            return;
        };
        let Some(storage) = (unsafe { editor.textStorage() }) else {
            return;
        };
        let len = storage.length();
        let (style, colour) =
            unsafe { (NSUnderlineStyleAttributeName, NSUnderlineColorAttributeName) };
        storage.removeAttribute_range(style, NSRange::new(0, len));
        storage.removeAttribute_range(colour, NSRange::new(0, len));
        if let Some(at) = offset.filter(|_| len > 0) {
            // Past the end (a value is missing there): the last character.
            let range = NSRange::new(at.min(len - 1), 1);
            unsafe {
                storage.addAttribute_value_range(
                    style,
                    &NSNumber::new_isize(objc2_app_kit::NSUnderlineStyle::Thick.0),
                    range,
                );
                storage.addAttribute_value_range(
                    colour,
                    &crate::dialogs::sheet_layout::native::colour(rgb),
                    range,
                );
            }
        }
    }
    pub fn text(&self, id: &str) -> String {
        if let Some(editor) = self.sheet.editors.get(id) {
            return editor.string().to_string();
        }
        if let Some(switch) = self
            .sheet
            .controls
            .get(id)
            .and_then(|c| c.downcast_ref::<objc2_app_kit::NSSwitch>())
        {
            return (switch.state() == objc2_app_kit::NSControlStateValueOn).to_string();
        }
        self.sheet
            .fields
            .get(id)
            .map(|f| f.stringValue().to_string())
            .unwrap_or_default()
    }
    pub fn popup(&self, id: &str) -> Option<usize> {
        let control = self.sheet.controls.get(id)?.clone();
        let popup = control.downcast::<NSPopUpButton>().ok()?;
        usize::try_from(popup.indexOfSelectedItem()).ok()
    }
    pub fn select(&self, id: &str, index: usize) {
        if let Some(popup) = self
            .sheet
            .controls
            .get(id)
            .and_then(|c| c.clone().downcast::<NSPopUpButton>().ok())
        {
            popup.selectItemAtIndex(index as isize);
        }
    }
    pub fn set_text(&self, id: &str, value: &str) {
        if let Some(field) = self.sheet.fields.get(id) {
            field.setStringValue(&NSString::from_str(value));
        }
    }
    pub fn enable(&self, id: &str, enabled: bool) {
        if let Some(button) = self.sheet.buttons.get(id) {
            button.setEnabled(enabled);
        }
    }
    pub fn choice(&self, id: &str) -> bool {
        self.sheet
            .controls
            .get(id)
            .and_then(|control| {
                control
                    .downcast_ref::<NSButton>()
                    .map(NSButton::state)
                    .or_else(|| {
                        control
                            .downcast_ref::<objc2_app_kit::NSSwitch>()
                            .map(|switch| switch.state())
                    })
            })
            .is_some_and(|state| state == objc2_app_kit::NSControlStateValueOn)
    }
    pub fn set_choice(&self, id: &str, selected: bool) {
        let state = if selected {
            objc2_app_kit::NSControlStateValueOn
        } else {
            objc2_app_kit::NSControlStateValueOff
        };
        if let Some(control) = self.sheet.controls.get(id) {
            if let Some(button) = control.downcast_ref::<NSButton>() {
                button.setState(state);
            } else if let Some(switch) = control.downcast_ref::<objc2_app_kit::NSSwitch>() {
                switch.setState(state);
            }
        }
    }
    /// The well's colour as `#RRGGBB`, only once the person has changed it: an
    /// untouched well never rewrites the authored string it was seeded from.
    pub fn changed_colour(&self, id: &str) -> Option<String> {
        let colour = well_colour(self.sheet.controls.get(id)?)?;
        (self.seeded.get(id) != Some(&colour)).then_some(colour)
    }
    pub fn close(&self) {
        gpui_macos::child_window::forget_sheet(&self.sheet.window);
        self.owner.endSheet(&self.sheet.window);
        self.sheet.window.orderOut(None);
    }
}

/// The macOS `SheetHost`: a small registry over the existing `OpenSheet`
/// presenter. Every method below delegates to the presenter without changing
/// its legacy behavior or stream.
pub struct AppKitSheetHost {
    tokens: pm_design::Tokens,
    sheets: BTreeMap<SheetId, OpenSheet>,
    next: u64,
}
impl AppKitSheetHost {
    pub fn new(tokens: pm_design::Tokens) -> Self {
        Self {
            tokens,
            sheets: BTreeMap::new(),
            next: 0,
        }
    }
    fn open_parts(
        &mut self,
        parts: SheetParts,
        owner: &WindowRef,
        first: Option<&str>,
        key_actions: Option<(String, String)>,
    ) -> Result<OpenSheetHandle, SheetError> {
        // Do not police an already attached sheet here: the established
        // presenter delegates that situation to AppKit, which queues it.
        let window = owner.ns_window();
        self.next += 1;
        let id = SheetId(self.next);
        let open = OpenSheet::present_typed(parts, window, first);
        if let Some((submit, cancel)) = key_actions {
            open.use_sheet_key_actions(&submit, &cancel);
        }
        let events = open.events.clone();
        self.sheets.insert(id, open);
        Ok(OpenSheetHandle { id, events })
    }
}
impl SheetHost for AppKitSheetHost {
    fn open_surface(
        &mut self,
        owner: &WindowRef,
        surface: Surface,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError> {
        let key_actions = surface_key_actions(&surface);
        let parts = from_surface(&surface, &self.tokens);
        self.open_parts(parts, owner, first, key_actions)
    }

    fn open_blueprint(
        &mut self,
        owner: &WindowRef,
        sheet: SheetBlueprint,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError> {
        let key_actions = blueprint_key_actions(&sheet);
        let parts = blueprint_parts(&sheet, &self.tokens)?;
        self.open_parts(parts, owner, first, key_actions)
    }

    fn text(&self, sheet: SheetId, id: &str) -> String {
        self.sheets
            .get(&sheet)
            .map_or_else(String::new, |sheet| sheet.text(id))
    }
    fn popup(&self, sheet: SheetId, id: &str) -> Option<usize> {
        self.sheets.get(&sheet)?.popup(id)
    }
    fn select(&mut self, sheet: SheetId, id: &str, index: usize) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.select(id, index);
        }
    }
    fn choice(&self, sheet: SheetId, id: &str) -> bool {
        self.sheets
            .get(&sheet)
            .is_some_and(|sheet| sheet.choice(id))
    }
    fn set_choice(&mut self, sheet: SheetId, id: &str, selected: bool) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.set_choice(id, selected);
        }
    }
    fn set_text(&mut self, sheet: SheetId, id: &str, value: &str) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.set_text(id, value);
        }
    }
    fn enable(&mut self, sheet: SheetId, id: &str, enabled: bool) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.enable(id, enabled);
        }
    }
    fn describe(&mut self, sheet: SheetId, id: &str, text: &str, rgb: u32) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.describe(id, text, rgb);
        }
    }
    fn mark(&mut self, sheet: SheetId, id: &str, utf16_offset: Option<usize>, rgb: u32) {
        if let Some(sheet) = self.sheets.get(&sheet) {
            sheet.mark(id, utf16_offset, rgb);
        }
    }
    fn changed_colour(&self, sheet: SheetId, id: &str) -> Option<String> {
        self.sheets.get(&sheet)?.changed_colour(id)
    }
    fn close(&mut self, sheet: SheetId) {
        if let Some(sheet) = self.sheets.remove(&sheet) {
            sheet.close();
        }
    }
}

fn surface_key_actions(surface: &Surface) -> Option<(String, String)> {
    if !surface.sheet_keys {
        return None;
    }
    let submit = surface.buttons.iter().find(|button| button.default)?.id;
    let cancel = surface
        .buttons
        .iter()
        .find(|button| button.id == "cancel" || button.label == "Cancel")?
        .id;
    Some((submit.into(), cancel.into()))
}

fn blueprint_key_actions(blueprint: &SheetBlueprint) -> Option<(String, String)> {
    if !blueprint.sheet_keys {
        return None;
    }
    let mut submit = None;
    let mut cancel = None;
    for row in &blueprint.rows {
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

fn note_rgb(kind: &SheetNoteKind, tokens: &pm_design::Tokens) -> u32 {
    match kind {
        SheetNoteKind::Muted => tokens.colors.muted,
        SheetNoteKind::Warning => tokens.colors.warning,
        SheetNoteKind::Danger => tokens.colors.danger,
    }
}

fn blueprint_note(
    sheet: &mut Sheet,
    descriptions: &mut BTreeMap<String, Retained<NSTextField>>,
    id: &str,
    note: Option<&SheetRowNote>,
    tokens: &pm_design::Tokens,
) {
    if let Some(note) = note {
        let reserve = note.reserve.as_deref().unwrap_or(&note.text);
        let label = sheet.note(&note.text, reserve, note_rgb(&note.kind, tokens));
        descriptions.insert(id.into(), label);
    }
}

fn configure_blueprint_button(spec: &crate::seams::sheet::SheetButtonSpec, button: &NSButton) {
    if let Some(label) = &spec.accessibility_label {
        button.setAccessibilityLabel(Some(&NSString::from_str(label)));
    }
    if let Some(tip) = &spec.tooltip {
        button.setToolTip(Some(&NSString::from_str(tip)));
    }
    if spec.toggle {
        button.setBordered(false);
        button.setButtonType(NSButtonType::PushOnPushOff);
        button.setState(if spec.selected {
            objc2_app_kit::NSControlStateValueOn
        } else {
            objc2_app_kit::NSControlStateValueOff
        });
    }
    if let Some(image) = &spec.image {
        button.setImage(
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(image),
                None,
            )
            .as_deref(),
        );
    }
}

/// Lowers the portable row blueprint to the same `Sheet` recipe the macOS
/// presenters use.
fn blueprint_parts(
    blueprint: &SheetBlueprint,
    tokens: &pm_design::Tokens,
) -> Result<SheetParts, SheetError> {
    blueprint.validate()?;
    let mtm = MainThreadMarker::new().unwrap();
    let mut sheet = Sheet::new(&blueprint.title, tokens, blueprint.wide, mtm);
    if let Some(line) = &blueprint.line {
        sheet.line(line, tokens.typography.body.into(), tokens.colors.secondary);
    }
    let mut descriptions = BTreeMap::new();
    for row in &blueprint.rows {
        let note_id = match row {
            SheetRowSpec::Text(row) => {
                sheet.text(&row.id, &row.label, &row.value, row.secure, row.enabled);
                sheet.set_edit_policy(&row.id, row.edit);
                Some(row.id.as_str())
            }
            SheetRowSpec::Number(row) => {
                sheet.number(&row.id, &row.label, &row.value, &row.unit, row.enabled);
                sheet.set_edit_policy(&row.id, row.edit);
                Some(row.id.as_str())
            }
            SheetRowSpec::Pair(row) => {
                sheet.pair(
                    &row.label,
                    [
                        (
                            row.first.id.as_str(),
                            row.first.label.as_str(),
                            row.first.value.as_str(),
                        ),
                        (
                            row.second.id.as_str(),
                            row.second.label.as_str(),
                            row.second.value.as_str(),
                        ),
                    ],
                    &row.unit,
                    row.enabled,
                );
                sheet.set_edit_policy(&row.first.id, row.edit);
                sheet.set_edit_policy(&row.second.id, row.edit);
                if let Some(button) = &row.trailing_button {
                    sheet.button(&button.id, &button.label, button.enabled, false, false);
                    let control = sheet.buttons[&button.id].clone();
                    configure_blueprint_button(button, &control);
                    sheet.trailing(&control);
                }
                Some(row.first.id.as_str())
            }
            SheetRowSpec::Editor(row) => {
                sheet.editor(&row.id, &row.label, &row.value, row.lines);
                sheet.set_edit_policy(&row.id, row.edit);
                Some(row.id.as_str())
            }
            SheetRowSpec::Popup(row) => {
                let popup = NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    NSRect::ZERO,
                    false,
                );
                for item in &row.items {
                    popup.addItemWithTitle(&NSString::from_str(item));
                }
                popup.selectItemAtIndex(row.selected as isize);
                popup.setEnabled(row.enabled);
                sheet.control(&row.id, &row.label, popup.into_super().into_super());
                Some(row.id.as_str())
            }
            SheetRowSpec::Swatch(row) => {
                let well = NSColorWell::initWithFrame(NSColorWell::alloc(mtm), NSRect::ZERO);
                well.setEnabled(row.enabled);
                if let Some(rgb) = hex_colour(&row.value) {
                    well.setColor(&crate::dialogs::sheet_layout::native::colour(rgb));
                }
                sheet.swatch(&row.id, &row.label, well);
                Some(row.id.as_str())
            }
            SheetRowSpec::Choice(row) => {
                match row.style {
                    SheetChoiceStyle::Checkbox => {
                        sheet.toggle(&row.id, &row.label, row.selected, row.enabled)
                    }
                    SheetChoiceStyle::Radio => {
                        let button = unsafe {
                            NSButton::radioButtonWithTitle_target_action(
                                &NSString::from_str(&row.label),
                                None,
                                None,
                                mtm,
                            )
                        };
                        button.setState(if row.selected {
                            objc2_app_kit::NSControlStateValueOn
                        } else {
                            objc2_app_kit::NSControlStateValueOff
                        });
                        button.setEnabled(row.enabled);
                        sheet.option(&row.id, button.into_super());
                    }
                }
                Some(row.id.as_str())
            }
            SheetRowSpec::Heading(row) => {
                sheet.heading(&row.title);
                None
            }
            SheetRowSpec::Button(_) => None,
        };
        if let Some(id) = note_id {
            let note = match row {
                SheetRowSpec::Text(row) => row.note.as_ref(),
                SheetRowSpec::Number(row) => row.note.as_ref(),
                SheetRowSpec::Pair(row) => row.note.as_ref(),
                SheetRowSpec::Editor(row) => row.note.as_ref(),
                SheetRowSpec::Popup(row) => row.note.as_ref(),
                SheetRowSpec::Swatch(row) => row.note.as_ref(),
                SheetRowSpec::Choice(row) => row.note.as_ref(),
                SheetRowSpec::Heading(_) | SheetRowSpec::Button(_) => None,
            };
            blueprint_note(&mut sheet, &mut descriptions, id, note, tokens);
            if let SheetRowSpec::Editor(row) = row
                && let Some(help) = &row.help
            {
                sheet.line(
                    &help.text,
                    tokens.typography.minimum.into(),
                    note_rgb(&help.kind, tokens),
                );
            }
        }
    }
    if let Some(warning) = &blueprint.warning {
        sheet.line(
            warning,
            tokens.typography.body.into(),
            tokens.colors.warning,
        );
    }
    let multiline = blueprint
        .rows
        .iter()
        .any(|row| matches!(row, SheetRowSpec::Editor(_)));
    for row in &blueprint.rows {
        if let SheetRowSpec::Button(button) = row {
            sheet.button(
                &button.id,
                &button.label,
                button.enabled,
                button.default,
                button.cancel,
            );
            configure_blueprint_button(button, &sheet.buttons[&button.id]);
            // Return is a newline in a multiline editor: its sheet applies on ⌘Return.
            if multiline
                && button.default
                && let Some(control) = sheet.buttons.get(&button.id)
            {
                control.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
            }
        }
    }
    let footer: Vec<&str> = blueprint.footer.iter().map(String::as_str).collect();
    sheet.footer(&footer, blueprint.footer_leading.as_deref());
    Ok((sheet, descriptions))
}

fn well_colour(control: &NSControl) -> Option<String> {
    let well = control.downcast_ref::<NSColorWell>()?;
    crate::colour_panel::hex(&well.color())
}
/// `#RGB` or `#RRGGBB`. Anything else leaves a well unseeded.
pub fn hex_colour(hex: &str) -> Option<u32> {
    let digits = hex.strip_prefix('#')?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(value),
        3 => {
            let (r, g, b) = ((value >> 8) & 15, (value >> 4) & 15, value & 15);
            Some(r * 0x110000 + g * 0x1100 + b * 0x11)
        }
        _ => None,
    }
}
/// The lines an expression's editor shows before it scrolls.
const EXPRESSION_LINES: usize = 7;
/// The lines a prose field (an About) shows before it scrolls.
const PROSE_LINES: usize = 5;
/// `Surface` forms: labelled controls in spec order and its footer buttons.
/// A multi-value number field makes one well per value: `{id}.0`, `{id}.1`.
/// Returns the sheet and its fields' description lines.
pub fn from_surface(surface: &Surface, tokens: &pm_design::Tokens) -> SheetParts {
    if !surface.expression_editor {
        let (sheet, descriptions) = blueprint_parts(&surface_blueprint(surface), tokens)
            .expect("a portable surface lowers to its blueprint");
        for field in &surface.fields {
            if let (Some(placeholder), Some(control)) =
                (field.placeholder, sheet.fields.get(&field.id))
            {
                control.setPlaceholderString(Some(&NSString::from_str(placeholder)));
            }
        }
        return (sheet, descriptions);
    }
    let mtm = MainThreadMarker::new().unwrap();
    let mut descriptions = BTreeMap::new();
    // An expression editor is the wide sheet: its field holds a line of source.
    let mut sheet = Sheet::new(&surface.title, tokens, surface.expression_editor, mtm);
    if let Some(line) = &surface.line {
        sheet.line(line, tokens.typography.body.into(), tokens.colors.secondary);
    }
    for field in &surface.fields {
        let value = field.values.first().map_or("", String::as_str);
        if let Some(group) = surface
            .groups
            .iter()
            .find(|g| g.fields.first() == Some(&field.id.as_str()))
        {
            sheet.heading(group.title);
        }
        match field.piece {
            NativePiece::NumberField if field.values.len() == 2 => {
                let (a, b) = (format!("{}.0", field.id), format!("{}.1", field.id));
                sheet.pair(
                    &field.label,
                    [
                        (&a, "Width", &field.values[0]),
                        (&b, "Height", &field.values[1]),
                    ],
                    &field.unit,
                    field.enabled,
                );
            }
            NativePiece::NumberField => {
                sheet.number(&field.id, &field.label, value, &field.unit, field.enabled)
            }
            NativePiece::ColourWell => {
                let well = NSColorWell::initWithFrame(NSColorWell::alloc(mtm), NSRect::ZERO);
                if let Some(rgb) = hex_colour(value) {
                    well.setColor(&crate::dialogs::sheet_layout::native::colour(rgb));
                }
                sheet.swatch(&field.id, &field.label, well);
            }
            NativePiece::PopUpButton => {
                let popup = NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    NSRect::ZERO,
                    false,
                );
                for item in &field.values {
                    popup.addItemWithTitle(&NSString::from_str(item));
                }
                popup.selectItemAtIndex(field.selected as isize);
                popup.setEnabled(field.enabled);
                sheet.control(&field.id, &field.label, popup.into_super().into_super());
            }
            // A yes-or-no field: the system switch, read back as "true" or
            // "false" (`OpenSheet::text`).
            NativePiece::Checkbox => {
                sheet.toggle(&field.id, &field.label, value == "true", field.enabled)
            }
            NativePiece::TextArea => sheet.prose(&field.id, &field.label, value, PROSE_LINES),
            _ if surface.expression_editor => {
                sheet.editor(&field.id, &field.label, value, EXPRESSION_LINES)
            }
            _ => sheet.text(&field.id, &field.label, value, field.secure, field.enabled),
        }
        if field.piece == NativePiece::NumberField && field.values.len() == 2 {
            let (a, b) = (format!("{}.0", field.id), format!("{}.1", field.id));
            sheet.set_edit_policy(&a, field.edit_policy);
            sheet.set_edit_policy(&b, field.edit_policy);
        } else {
            sheet.set_edit_policy(&field.id, field.edit_policy);
        }
        if let (Some(placeholder), Some(control)) = (field.placeholder, sheet.fields.get(&field.id))
        {
            control.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        }
        if let Some(text) = &field.description {
            // Reserve the longest thing the line says (a duration's cut-off warning).
            let reserve = if field.id == "duration" {
                crate::dialogs::cut_many(99)
            } else {
                text.clone()
            };
            let rgb = if field.warning {
                tokens.colors.warning
            } else {
                tokens.colors.muted
            };
            if surface.expression_editor {
                // Under an expression, on the sheet's text column: what the
                // parser makes of what is typed (two lines kept for it, so
                // the sheet never changes height), then the names an
                // expression can use.
                let (status, bad) = crate::expression_sheet::status(value);
                let label = sheet.line_reserving(
                    &status,
                    "\n",
                    tokens.typography.label.into(),
                    if bad { tokens.colors.danger } else { rgb },
                );
                descriptions.insert(field.id.clone(), label);
                sheet.line(text, tokens.typography.minimum.into(), tokens.colors.muted);
            } else {
                let label = sheet.note(text, &reserve, rgb);
                descriptions.insert(field.id.clone(), label);
            }
        }
        if let Some(error) = field.error {
            sheet.note(error, error, tokens.colors.danger);
        }
    }
    if let Some(warning) = &surface.warning {
        sheet.line(
            warning,
            tokens.typography.minimum.into(),
            tokens.colors.warning,
        );
    }
    let mut order = Vec::new();
    for button in &surface.buttons {
        sheet.button(
            button.id,
            button.label,
            button.enabled,
            button.default,
            button.label == "Cancel",
        );
        // Return is a new line in an editor: its sheet applies on ⌘Return.
        if surface.expression_editor
            && button.default
            && let Some(button) = sheet.buttons.get(button.id)
        {
            button.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        }
        order.push(button.id);
    }
    sheet.footer(&order, None);
    (sheet, descriptions)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hex_seeds_only_what_it_can_read() {
        assert_eq!(hex_colour("#1a1a2e"), Some(0x1a1a2e));
        assert_eq!(hex_colour("#fff"), Some(0xffffff));
        assert_eq!(hex_colour("#FFFFFF00"), None);
        assert_eq!(hex_colour("red"), None);
        assert_eq!(hex_colour(""), None);
    }
}
