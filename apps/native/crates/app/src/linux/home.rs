//! Linux Home/project library surface over the shared library controller.

use super::{Editor, project, routing};
use crate::platform::{PickKind, PlatformIo};
use crate::seams::alert::{AlertHost, AlertOutcome};
use crate::seams::sheet::{
    OpenSheetHandle, SheetBlueprint, SheetButtonSpec, SheetError, SheetEvent, SheetHost, SheetId,
    SheetRowSpec, SheetTextRow, SizeEditDecision, size_edit_decision,
};
use crate::surfaces::library::controller::{Content, HostEffect, LibraryController};
use crate::surfaces::library::kernel::KernelLibraryPort;
use crate::surfaces::library::model::{Layout, MenuAction, Query, Row, Section, Sort, ago};
use crate::surfaces::new_project;
use gpui::{prelude::*, *};
use pm_kernel::KernelHandle;
use pm_kernel::session::ShellReply;
use pm_shell::text_input::{TextEvent, TextInput, TextInputKind, TextInputView};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

const CARD_WIDTH: f32 = 236.;
const CARD_HEIGHT: f32 = 178.;
const POSTER_HEIGHT: f32 = 112.;
const PRESET_COUNT: usize = pm_builtins::RESOLUTIONS.len();

/// What Home needs from the Linux editor window that owns it.
pub(crate) trait HomeOwner {
    fn window_key(&self) -> u64;
    fn open_prepared(&self, open: PreparedOpen, cx: &mut App);
    fn focus_project(&self, project: &str, cx: &mut App);
    fn reveal(&self, path: &Path, cx: &mut App);
    fn open_project_file(&self, path: PathBuf, cx: &mut App);
    fn open_sheet(
        &self,
        blueprint: SheetBlueprint,
        first: Option<&str>,
        cx: &mut App,
    ) -> Result<OpenSheetHandle, SheetError>;
    fn sheet_text(&self, sheet: SheetId, id: &str, cx: &mut App) -> String;
    fn sheet_popup(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<usize>;
    fn sheet_swatch(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<String>;
    fn sheet_changed_colour(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<String>;
    fn sheet_set_text(&self, sheet: SheetId, id: &str, value: &str, cx: &mut App);
    fn sheet_select(&self, sheet: SheetId, id: &str, index: usize, cx: &mut App);
    fn sheet_enable(&self, sheet: SheetId, id: &str, enabled: bool, cx: &mut App);
    fn sheet_close(&self, sheet: SheetId, cx: &mut App);
    fn sheets_notify(&self, cx: &mut App);
    fn refresh_other_homes(&self, cx: &mut App);
    fn alert_bool(
        &self,
        alert: crate::seams::alert::Alert<bool>,
        cx: &mut App,
    ) -> Option<async_channel::Receiver<Option<AlertOutcome<bool>>>>;
    fn message(&self, message: String, cx: &mut App);

    /// The sheet/alert modal belonging to this owner window, when the owner
    /// presents modals itself. Test owners and surfaces without modal hosting
    /// draw none.
    fn modal_element(&self, _owner: &crate::seams::window::WindowRef) -> Option<AnyElement> {
        None
    }
}

#[derive(Clone)]
pub(crate) struct PreparedOpen {
    pub reply: ShellReply,
    pub name: String,
    pub file: Option<PathBuf>,
    pub new_window: bool,
    pub created: bool,
}

/// Linux owner adapter: the Home surface never sees or fakes macOS's
/// `session::Controller`; it sees this narrow editor-backed contract.
#[derive(Clone)]
pub(crate) struct EditorHomeOwner {
    editor: WeakEntity<Editor>,
    window_key: u64,
}

impl EditorHomeOwner {
    pub(crate) fn new(editor: WeakEntity<Editor>, window_key: u64) -> Self {
        Self { editor, window_key }
    }

    fn update<R>(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Editor, &mut Context<Editor>) -> R,
    ) -> Option<R> {
        let editor = self.editor.upgrade()?;
        Some(editor.update(cx, f))
    }

    fn read<R>(&self, cx: &App, f: impl FnOnce(&Editor) -> R) -> Option<R> {
        let editor = self.editor.upgrade()?;
        Some(f(editor.read(cx)))
    }
}

impl HomeOwner for EditorHomeOwner {
    fn window_key(&self) -> u64 {
        self.window_key
    }

    fn open_prepared(&self, open: PreparedOpen, cx: &mut App) {
        match &open.reply {
            ShellReply::Opened { session, .. } => {
                routing::adopt_opened_session(self.window_key, session.clone(), open.new_window, cx)
            }
            ShellReply::RecoveryRequired { .. } => {
                let _ = self.update(cx, |editor, cx| {
                    editor.answer_prepared_recovery(open.clone(), cx)
                });
            }
            _ => self.message("The project could not be opened".into(), cx),
        }
    }

    fn focus_project(&self, project: &str, cx: &mut App) {
        if !routing::focus_project(project, cx) {
            self.message("The project window is no longer open".into(), cx);
        }
    }

    fn reveal(&self, path: &Path, cx: &mut App) {
        crate::project_actions::reveal(&crate::platform::linux::io(cx), path);
    }

    fn open_project_file(&self, path: PathBuf, cx: &mut App) {
        let path = project::absolute_file_path(&path);
        cx.defer(move |cx| {
            let _ = routing::open_external(path, None, cx);
        });
    }

    fn open_sheet(
        &self,
        blueprint: SheetBlueprint,
        first: Option<&str>,
        cx: &mut App,
    ) -> Result<OpenSheetHandle, SheetError> {
        self.update(cx, |editor, _| {
            let owner = editor.window_ref();
            editor.sheet_host.open_blueprint(&owner, blueprint, first)
        })
        .unwrap_or(Err(SheetError::OwnerUnavailable))
    }

    fn sheet_text(&self, sheet: SheetId, id: &str, cx: &mut App) -> String {
        self.read(cx, |editor| editor.sheet_host.text(sheet, id))
            .unwrap_or_default()
    }

    fn sheet_popup(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<usize> {
        self.read(cx, |editor| editor.sheet_host.popup(sheet, id))
            .flatten()
    }

    fn sheet_swatch(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<String> {
        self.read(cx, |editor| editor.sheet_host.swatch(sheet, id))
            .flatten()
    }

    fn sheet_changed_colour(&self, sheet: SheetId, id: &str, cx: &mut App) -> Option<String> {
        self.read(cx, |editor| editor.sheet_host.changed_colour(sheet, id))
            .flatten()
    }

    fn sheet_set_text(&self, sheet: SheetId, id: &str, value: &str, cx: &mut App) {
        let _ = self.update(cx, |editor, _| editor.sheet_host.set_text(sheet, id, value));
    }

    fn sheet_select(&self, sheet: SheetId, id: &str, index: usize, cx: &mut App) {
        let _ = self.update(cx, |editor, _| editor.sheet_host.select(sheet, id, index));
    }

    fn sheet_enable(&self, sheet: SheetId, id: &str, enabled: bool, cx: &mut App) {
        let _ = self.update(cx, |editor, _| editor.sheet_host.enable(sheet, id, enabled));
    }

    fn sheet_close(&self, sheet: SheetId, cx: &mut App) {
        let _ = self.update(cx, |editor, _| editor.sheet_host.close(sheet));
    }

    fn sheets_notify(&self, cx: &mut App) {
        let _ = self.update(cx, |editor, sheet_cx| editor.sheet_host.notify(sheet_cx));
    }

    fn refresh_other_homes(&self, cx: &mut App) {
        routing::refresh_homes(self.window_key, cx);
    }

    fn alert_bool(
        &self,
        alert: crate::seams::alert::Alert<bool>,
        cx: &mut App,
    ) -> Option<async_channel::Receiver<Option<AlertOutcome<bool>>>> {
        self.update(cx, |editor, cx| {
            let owner = editor.window_ref();
            editor.alert_host.show(&owner, alert, cx).answer
        })
    }

    fn message(&self, message: String, cx: &mut App) {
        let _ = self.update(cx, |editor, cx| editor.message(message, cx));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HomePreferences {
    section: Section,
    sort: Sort,
    layout: Layout,
}

impl Section {
    fn from_home_key(key: &str) -> Self {
        Self::from_key(key)
    }
}

fn preferences_path(profile: &Path) -> PathBuf {
    profile.join("home-preferences.json")
}

fn load_preferences(profile: &Path) -> HomePreferences {
    let Ok(text) = std::fs::read_to_string(preferences_path(profile)) else {
        return HomePreferences::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HomePreferences::default();
    };
    HomePreferences {
        section: value["section"]
            .as_str()
            .map(Section::from_home_key)
            .unwrap_or_default(),
        sort: value["sort"]
            .as_str()
            .map(Sort::from_key)
            .unwrap_or_default(),
        layout: value["layout"]
            .as_str()
            .map(Layout::from_key)
            .unwrap_or_default(),
    }
}

fn save_preferences(profile: &Path, preferences: HomePreferences) {
    if let Some(parent) = preferences_path(profile).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let value = serde_json::json!({
        "section": preferences.section.key(),
        "sort": preferences.sort.key(),
        "layout": preferences.layout.key(),
    });
    let _ = std::fs::write(preferences_path(profile), value.to_string());
}

pub(crate) struct LinuxHome {
    owner: Rc<dyn HomeOwner>,
    controller: LibraryController<KernelLibraryPort>,
    profile: PathBuf,
    search: Entity<TextInputView>,
    focus: FocusHandle,
    notice: Option<String>,
    new_project_sheet: Option<SheetId>,
    rename_sheet: Option<SheetId>,
    delete_toast: Option<Entity<crate::action_toast::ToastView>>,
    layout: Layout,
    kernel: Option<KernelHandle>,
    library_started: bool,
    library_waiting: bool,
    home_visible: bool,
}

impl LinuxHome {
    pub(crate) fn new(
        kernel: KernelHandle,
        profile: PathBuf,
        owner: Rc<dyn HomeOwner>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            KernelLibraryPort::inactive(),
            Some(kernel),
            profile,
            owner,
            cx,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_port(
        port: KernelLibraryPort,
        profile: PathBuf,
        owner: Rc<dyn HomeOwner>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(port, None, profile, owner, cx)
    }

    fn build(
        port: KernelLibraryPort,
        kernel: Option<KernelHandle>,
        profile: PathBuf,
        owner: Rc<dyn HomeOwner>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut controller = LibraryController::new(port);
        let preferences = load_preferences(&profile);
        controller.query = Query {
            section: preferences.section,
            sort: preferences.sort,
            text: String::new(),
        };
        let search = cx.new(|cx| {
            let mut input = TextInputView::with_kind(
                TextInputKind::Primary,
                "Search Projects",
                String::new(),
                pm_shell::scale().clone(),
                cx,
            );
            input.set_placeholder("Search");
            input
        });
        let events = search.read(cx).events();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let TextEvent::Changed(text) = event else {
                    continue;
                };
                let _ = this.update(cx, |home, cx| home.set_search(text, cx));
            }
        })
        .detach();
        Self {
            owner,
            controller,
            profile,
            search,
            focus: cx.focus_handle().tab_stop(true),
            notice: None,
            new_project_sheet: None,
            rename_sheet: None,
            delete_toast: None,
            layout: preferences.layout,
            kernel,
            library_started: false,
            library_waiting: false,
            home_visible: false,
        }
    }

    /// Home's worker starts when Home is first drawn, not when its window is
    /// born: a project window that never returns to Home carries no library
    /// worker or duplicate startup load.
    pub(crate) fn activate_library(&mut self, cx: &mut Context<Self>) {
        if self.library_started {
            return;
        }
        self.library_started = true;
        let Some(kernel) = self.kernel.clone() else {
            return;
        };
        #[cfg(feature = "linux-compile-shell")]
        let (wake, wake_rx): (Arc<dyn Fn() + Send + Sync>, std::sync::mpsc::Receiver<()>) = {
            // The compile shell's worker is a foreign thread. It writes into
            // a synchronous queue and the foreground polls on the executor's
            // own timer; waking GPUI's scheduler directly is forbidden.
            let (wake_tx, wake_rx) = std::sync::mpsc::channel();
            (
                Arc::new(move || {
                    let _ = wake_tx.send(());
                }),
                wake_rx,
            )
        };
        #[cfg(not(feature = "linux-compile-shell"))]
        let (wake, wake_rx): (
            Arc<dyn Fn() + Send + Sync>,
            Option<async_channel::Receiver<()>>,
        ) = {
            #[cfg(not(test))]
            {
                let (wake_tx, wake_rx) = async_channel::unbounded();
                (
                    Arc::new(move || {
                        let _ = wake_tx.try_send(());
                    }),
                    Some(wake_rx),
                )
            }
            // GPUI's deterministic test scheduler forbids a library worker
            // thread waking foreground tasks. Tests ordinarily inject a queued
            // port; if a production home is rendered in one, its completions
            // are still picked up by the render-time poll.
            #[cfg(test)]
            {
                (Arc::new(|| {}), None)
            }
        };
        if let Err(error) =
            self.controller
                .port
                .activate(kernel.clone(), self.profile.clone(), wake)
        {
            self.notice = Some(format!("Your projects can’t be shown: {error}"));
            return;
        }
        self.library_waiting = true;
        let attachment = project::attachment(&kernel, &self.profile);
        let attached = cx.background_spawn(async move { attachment.wait() });
        cx.spawn(async move |this, cx| {
            let result = attached.await;
            let _ = this.update(cx, |home, cx| {
                home.library_waiting = false;
                // Even a failed attachment is followed by one load: its failure
                // takes the controller's ordinary unavailable/error path.
                let _ = result;
                let _ = home.controller.refresh();
                home.pump(cx);
            });
        })
        .detach();
        #[cfg(feature = "linux-compile-shell")]
        cx.spawn(async move |this, cx| {
            loop {
                match wake_rx.try_recv() {
                    Ok(()) => {
                        while wake_rx.try_recv().is_ok() {}
                        if this
                            .update(cx, |home, cx| {
                                home.poll_and_pump(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(20))
                            .await;
                    }
                }
            }
        })
        .detach();
        #[cfg(not(feature = "linux-compile-shell"))]
        if let Some(wake_rx) = wake_rx {
            cx.spawn(async move |this, cx| {
                while wake_rx.recv().await.is_ok() {
                    let _ = this.update(cx, |home, cx| {
                        home.poll_and_pump(cx);
                    });
                }
            })
            .detach();
        }
    }

    #[cfg(test)]
    pub(crate) fn controller(&self) -> &LibraryController<KernelLibraryPort> {
        &self.controller
    }

    pub(crate) fn library_controller(&self) -> &LibraryController<KernelLibraryPort> {
        &self.controller
    }

    pub(crate) fn library_controller_mut(&mut self) -> &mut LibraryController<KernelLibraryPort> {
        &mut self.controller
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub(crate) fn modal_element(&self, window_key: u64) -> Option<AnyElement> {
        self.owner
            .modal_element(&crate::seams::window::WindowRef::new(window_key))
    }

    fn save_preferences(&self) {
        save_preferences(
            &self.profile,
            HomePreferences {
                section: self.controller.query.section,
                sort: self.controller.query.sort,
                layout: self.layout,
            },
        );
    }

    fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        let mut query = self.controller.query.clone();
        query.section = section;
        let _ = self.controller.set_query(query);
        self.save_preferences();
        self.pump(cx);
    }

    fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        let mut query = self.controller.query.clone();
        query.sort = sort;
        let _ = self.controller.set_query(query);
        self.save_preferences();
        self.pump(cx);
    }

    fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.layout = layout;
        self.save_preferences();
        cx.notify();
    }

    fn set_search(&mut self, text: String, cx: &mut Context<Self>) {
        if text == self.controller.query.text {
            return;
        }
        let mut query = self.controller.query.clone();
        query.text = text;
        let _ = self.controller.set_query(query);
        self.pump(cx);
    }

    fn begin_new_project(&mut self, cx: &mut Context<Self>) {
        let owner = self.owner.window_key().to_string();
        let default = crate::project_library_shared::default_format();
        if self.controller.begin_new(owner, None, &default).is_err() {
            self.notice = Some("Finish the sheet that is already open first.".into());
        }
        self.pump(cx);
    }

    fn pick_project_file(&mut self, cx: &mut Context<Self>) {
        let owner = self.owner.clone();
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(
                &crate::seams::window::WindowRef::new(owner.window_key()),
                PickKind::Project {
                    save: false,
                    suggested_name: "Project.pmv".into(),
                    start: None,
                },
            )
        };
        cx.spawn(async move |_this, cx| {
            let result = chosen.recv().await.ok().and_then(Result::ok).flatten();
            if let Some(path) = result.and_then(|paths| paths.into_iter().next()) {
                let _ = cx.update(|cx| owner.open_project_file(path, cx));
            }
        })
        .detach();
    }

    fn menu_action(&mut self, id: String, action: MenuAction, cx: &mut Context<Self>) {
        let _ = self.controller.select(&id);
        if let Err(error) = self.controller.menu(&id, action) {
            self.notice = Some(format!("The project action was not available: {error:?}"));
        }
        self.pump(cx);
    }

    fn alert_answer(
        &mut self,
        serial: u64,
        alert: crate::seams::alert::Alert<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(answer) = self.owner.alert_bool(alert, cx) else {
            let _ = self.controller.answer(serial, None);
            return;
        };
        cx.spawn(async move |this, cx| {
            let confirmed = answer
                .recv()
                .await
                .ok()
                .flatten()
                .map(|outcome| outcome.action);
            let _ = this.update(cx, |home, cx| {
                let _ = home.controller.answer(serial, confirmed);
                home.pump(cx);
            });
        })
        .detach();
    }

    fn poll_and_pump(&mut self, cx: &mut Context<Self>) {
        let was_busy = self.controller.busy();
        self.controller.poll();
        if was_busy && !self.controller.busy() {
            self.owner.refresh_other_homes(cx);
        }
        self.pump(cx);
        self.sync_new_project_buttons(cx);
    }

    fn sync_new_project_buttons(&mut self, cx: &mut Context<Self>) {
        let (Some(sheet), Some(form)) = (self.new_project_sheet, self.controller.form.as_ref())
        else {
            return;
        };
        self.owner
            .sheet_enable(sheet, "create", form.can_create(), cx);
        self.owner
            .sheet_enable(sheet, "cancel", !form.submitting, cx);
        self.owner.sheets_notify(cx);
    }

    pub(crate) fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let reappeared = visible && !self.home_visible;
        self.home_visible = visible;
        if reappeared && self.library_started {
            let _ = self.controller.refresh();
            self.pump(cx);
        }
    }

    pub(crate) fn refresh_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.home_visible && self.library_started {
            let _ = self.controller.refresh();
            self.pump(cx);
        }
    }

    pub(crate) fn pump(&mut self, cx: &mut Context<Self>) {
        for effect in self.controller.take_effects() {
            match effect {
                HostEffect::Rename { id } => self.show_rename(id, cx),
                HostEffect::ShowNewProject => self.show_new_project(cx),
                HostEffect::CloseNewProject => self.close_new_project(cx),
                HostEffect::Alert { serial, alert } => self.alert_answer(serial, alert, cx),
                HostEffect::Reveal(path) => self.owner.reveal(&path, cx),
                HostEffect::FocusProject(id) => self.owner.focus_project(&id, cx),
                HostEffect::OpenEditor {
                    reply,
                    name,
                    file,
                    new_window,
                    created,
                } => {
                    self.close_new_project(cx);
                    self.owner.open_prepared(
                        PreparedOpen {
                            reply,
                            name,
                            file,
                            new_window,
                            created,
                        },
                        cx,
                    );
                }
                HostEffect::Announce(text) => {
                    self.notice = (!text.is_empty()).then_some(text);
                }
                HostEffect::Deleted { id, message } => self.show_deleted_toast(id, message, cx),
                HostEffect::IntegrationGap(gap) => eprintln!("Project Library: {gap}"),
                HostEffect::Diagnostic(detail) => {
                    crate::error_log::shared(cx)
                        .borrow_mut()
                        .push("Library", &detail);
                }
            }
        }
        cx.notify();
    }

    fn show_deleted_toast(&mut self, id: String, message: String, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        self.delete_toast = Some(cx.new(|cx| {
            crate::action_toast::ToastView::new(
                message,
                move |cx| {
                    let _ = weak.update(cx, |home, cx| {
                        let _ = home.controller.restore_deleted(id.clone());
                        home.pump(cx);
                    });
                },
                cx,
            )
        }));
    }

    fn show_rename(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(draft) = self.controller.rename.clone() else {
            return;
        };
        if draft.id != id {
            return;
        }
        let blueprint = SheetBlueprint {
            title: "Rename Project".into(),
            line: None,
            warning: None,
            wide: false,
            rows: vec![
                SheetRowSpec::Text(SheetTextRow {
                    id: "name".into(),
                    label: "Name".into(),
                    value: draft.text,
                    secure: false,
                    enabled: true,
                    edit: crate::seams::sheet::EditPolicy::CONTINUOUS,
                    note: None,
                }),
                SheetRowSpec::Button(SheetButtonSpec::action("apply", "Rename", true, false)),
                SheetRowSpec::Button(SheetButtonSpec::action("cancel", "Cancel", false, true)),
            ],
            footer: vec!["apply".into(), "cancel".into()],
            footer_leading: None,
            sheet_keys: true,
        };
        let Ok(sheet) = self.owner.open_sheet(blueprint, Some("name"), cx) else {
            self.owner
                .message("The rename sheet could not be opened".into(), cx);
            return;
        };
        self.rename_sheet = Some(sheet.id);
        let events = sheet.events.clone();
        let sheet_id = sheet.id;
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |home, cx| home.rename_event(sheet_id, &event, cx));
                if matches!(done, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn rename_event(&mut self, sheet: SheetId, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        match event {
            SheetEvent::Changed { id, value } | SheetEvent::Committed { id, value }
                if id == "name" =>
            {
                if let Some(rename) = self.controller.rename.as_mut() {
                    rename.text = value.clone();
                }
                false
            }
            SheetEvent::Action(action) if action == "apply" => {
                if let Some(rename) = self.controller.rename.as_mut() {
                    rename.text = self.owner.sheet_text(sheet, "name", cx);
                }
                let _ = self.controller.commit_rename();
                self.owner.sheet_close(sheet, cx);
                self.rename_sheet = None;
                self.pump(cx);
                true
            }
            SheetEvent::Cancelled | SheetEvent::Action(_)
                if matches!(event, SheetEvent::Cancelled)
                    || matches!(event, SheetEvent::Action(action) if action == "cancel") =>
            {
                self.controller.escape();
                self.owner.sheet_close(sheet, cx);
                self.rename_sheet = None;
                self.pump(cx);
                true
            }
            _ => false,
        }
    }

    fn show_new_project(&mut self, cx: &mut Context<Self>) {
        if self.new_project_sheet.is_some() {
            return;
        }
        let Some(form) = self.controller.form.clone() else {
            return;
        };
        let Ok(sheet) = self
            .owner
            .open_sheet(new_project::blueprint(&form), Some("name"), cx)
        else {
            self.owner
                .message("The New Project sheet could not be opened".into(), cx);
            return;
        };
        self.owner
            .sheet_enable(sheet.id, "create", form.can_create(), cx);
        self.owner.sheets_notify(cx);
        self.new_project_sheet = Some(sheet.id);
        let events = sheet.events.clone();
        let sheet_id = sheet.id;
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |home, cx| home.new_project_event(sheet_id, &event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn new_project_event(
        &mut self,
        sheet: SheetId,
        event: &SheetEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(form) = self.controller.form.as_mut() {
            form.name = self.owner.sheet_text(sheet, "name", cx);
            form.fps = self.owner.sheet_text(sheet, "fps", cx);
            form.duration = self.owner.sheet_text(sheet, "duration", cx);
            if let Some(colour) = self.owner.sheet_swatch(sheet, "background", cx) {
                form.background = colour;
            }
            let width = self.owner.sheet_text(sheet, "width", cx);
            let height = self.owner.sheet_text(sheet, "height", cx);
            let decision = size_edit_decision(
                event,
                form.linked == Some(true),
                &width,
                &height,
                &form.width,
                &form.height,
                "create",
            );
            match event {
                SheetEvent::Committed { id, .. } if id == "width" || id == "height" => {
                    match decision {
                        SizeEditDecision::Rebalance { width, draft } => {
                            let _ = form.edit_dimension(width, draft);
                        }
                        SizeEditDecision::AcceptPair { width, height } => {
                            let _ = form.edit_size(width, height);
                        }
                        SizeEditDecision::None => {}
                    }
                    self.owner.sheet_set_text(sheet, "width", &form.width, cx);
                    self.owner.sheet_set_text(sheet, "height", &form.height, cx);
                }
                SheetEvent::Action(id) if id == "link" => {
                    form.linked = form.linked.map(|linked| !linked);
                }
                SheetEvent::Action(id) if id == "resolution" => {
                    let index = self
                        .owner
                        .sheet_popup(sheet, "resolution", cx)
                        .filter(|index| *index < PRESET_COUNT);
                    let _ = form.choose_preset(index);
                    self.owner.sheet_set_text(sheet, "width", &form.width, cx);
                    self.owner.sheet_set_text(sheet, "height", &form.height, cx);
                }
                // Create takes what the fields show, even if Return beat the
                // end of an edit; mid-edit unlocked sizes track as typed.
                _ => {
                    if let SizeEditDecision::AcceptPair { width, height } = decision {
                        let _ = form.edit_size(width, height);
                    }
                }
            }
            self.owner
                .sheet_enable(sheet, "create", form.can_create(), cx);
            self.owner.sheets_notify(cx);
        }
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(action) if action == "cancel")
        {
            if self
                .controller
                .form
                .as_ref()
                .is_some_and(|form| form.submitting)
            {
                return false;
            }
            self.controller.escape();
            self.owner.sheet_close(sheet, cx);
            self.new_project_sheet = None;
            self.pump(cx);
            true
        } else if matches!(event, SheetEvent::Action(action) if action == "create") {
            if self.controller.create().is_err() {
                self.notice = Some("The project couldn’t be created.".into());
            } else {
                self.owner.sheet_enable(sheet, "create", false, cx);
                self.owner.sheet_enable(sheet, "cancel", false, cx);
                self.owner.sheets_notify(cx);
            }
            self.pump(cx);
            false
        } else {
            false
        }
    }

    fn close_new_project(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.new_project_sheet.take() {
            self.owner.sheet_close(sheet, cx);
        }
    }

    fn facts(&self, row: &Row, now: i64) -> String {
        let facts = row.facts(now);
        let repeated = self
            .controller
            .rows
            .iter()
            .filter(|other| other.title() == row.title())
            .count()
            > 1;
        if !repeated {
            return facts;
        }
        let (verb, at) = if row.trashed {
            ("Deleted", row.deleted_ms.or(row.modified_ms))
        } else {
            ("Edited", row.modified_ms)
        };
        at.map_or(facts.clone(), |at| {
            facts.replacen(
                &format!("{verb} {}", ago(Some(at), now)),
                &format!("{verb} {}", crate::project_library_shared::exact_time(at)),
                1,
            )
        })
    }

    fn action_button(
        &self,
        row: &Row,
        action: MenuAction,
        label: &'static str,
        tokens: &pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row.id.clone();
        let c = &tokens.colors;
        div()
            .id(SharedString::from(format!(
                "home-action-{label}-{}",
                row.id
            )))
            .role(Role::Button)
            .aria_label(format!("{label} {}", row.title()))
            .px(px(tokens.space.sm))
            .h(px(22.))
            .flex()
            .items_center()
            .rounded(px(tokens.radius.sm))
            .bg(rgb(c.fill))
            .text_size(px(11.))
            .text_color(rgb(c.text))
            .cursor_pointer()
            .hover_style(|style| style.bg(rgb(c.fill_strong)))
            .on_click(cx.listener(move |home, _, _, cx| {
                home.menu_action(id.clone(), action, cx);
            }))
            .child(label)
            .into_any_element()
    }

    fn card(
        &self,
        row: Row,
        tokens: &pm_design::Tokens,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = &tokens.colors;
        let selected = self.controller.selected.as_deref() == Some(row.id.as_str());
        let card_radius = tokens.radius.lg;
        let poster_radius = tokens.radius.nested(card_radius, tokens.space.sm);
        let title = row.title();
        let facts = self.facts(&row, now);
        let open_id = row.id.clone();
        let menu_items = crate::surfaces::library::model::context_menu(&row)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let mut actions = div()
            .id(SharedString::from(format!("home-actions-{}", row.id)))
            .flex()
            .flex_wrap()
            .gap(px(tokens.space.xs));
        for action in menu_items {
            let label = match action {
                MenuAction::OpenNewWindow => "New Window",
                MenuAction::Reveal => "Reveal",
                MenuAction::DeleteImmediately => "Delete",
                MenuAction::PutBack => "Put Back",
                MenuAction::Trash => "Trash",
                other => other.label(),
            };
            actions = actions.child(self.action_button(&row, action, label, tokens, cx));
        }
        let width = if self.layout == Layout::List {
            640.
        } else {
            CARD_WIDTH
        };
        let height = if self.layout == Layout::List {
            112.
        } else {
            CARD_HEIGHT
        };
        div()
            .id(SharedString::from(format!("home-card-{}", row.id)))
            .debug_selector(|| format!("home-card-{}", row.id))
            .role(Role::Button)
            .aria_label(title.clone())
            .flex()
            .flex_col()
            .gap(px(tokens.space.sm))
            .w(px(width))
            .h(px(height))
            .p(px(tokens.space.sm))
            .rounded(px(card_radius))
            .bg(rgb(if selected { c.selected_fill } else { c.raised }))
            .border_1()
            .border_color(rgb(if selected { c.accent } else { c.hairline }))
            .cursor_pointer()
            .hover_style(|style| style.bg(rgb(c.hover)))
            .on_click(cx.listener(move |home, event: &ClickEvent, _, cx| {
                let _ = home.controller.select(&open_id);
                if event.click_count() >= 2 {
                    let _ = home
                        .controller
                        .double_click(&open_id, event.modifiers().alt);
                }
                home.pump(cx);
            }))
            .child(
                div()
                    .h(px(if self.layout == Layout::List {
                        42.
                    } else {
                        POSTER_HEIGHT
                    }))
                    .w_full()
                    .rounded(px(poster_radius))
                    .bg(rgb(c.field))
                    .border_1()
                    .border_color(rgb(c.hairline))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(c.faint))
                            .child("Poster unavailable on Linux"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens.space.xs))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(tokens.typography.body))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(c.text))
                            .child(title),
                    )
                    .children(row.open.then(|| {
                        div()
                            .px(px(tokens.space.xs))
                            .rounded(px(tokens.radius.xs))
                            .bg(rgb(c.fill_strong))
                            .text_size(px(10.))
                            .text_color(rgb(c.secondary))
                            .child("Open")
                    })),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(c.muted))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(facts),
            )
            .child(actions)
            .into_any_element()
    }

    fn nav_button(
        &self,
        id: &'static str,
        label: &'static str,
        section: Section,
        tokens: &pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.controller.query.section == section;
        let c = &tokens.colors;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .h(px(30.))
            .px(px(tokens.space.md))
            .flex()
            .items_center()
            .rounded(px(tokens.radius.md))
            .bg(rgb(if active {
                c.fill_strong
            } else {
                c.panel_secondary
            }))
            .text_color(rgb(if active { c.text } else { c.secondary }))
            .text_size(px(tokens.typography.body))
            .cursor_pointer()
            .hover_style(|style| style.bg(rgb(c.hover)))
            .on_click(cx.listener(move |home, _, _, cx| home.set_section(section, cx)))
            .child(label)
            .into_any_element()
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        tokens: &pm_design::Tokens,
        primary: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let c = &tokens.colors;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .h(px(28.))
            .px(px(tokens.space.md))
            .flex()
            .items_center()
            .rounded(px(tokens.radius.md))
            .bg(rgb(if primary { c.accent } else { c.fill }))
            .text_color(rgb(if primary { c.selected_text } else { c.text }))
            .text_size(px(12.))
            .cursor_pointer()
            .hover_style(|style| style.bg(rgb(if primary { c.accent } else { c.fill_strong })))
            .on_click(cx.listener(move |home, _, _, cx| action(home, cx)))
            .child(label)
            .into_any_element()
    }

    fn sidebar(&self, tokens: &pm_design::Tokens, cx: &mut Context<Self>) -> AnyElement {
        let c = &tokens.colors;
        div()
            .id("home-sidebar")
            .debug_selector(|| "home-sidebar".into())
            .w(px(188.))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(tokens.space.xs))
            .p(px(tokens.space.md))
            .bg(rgb(c.panel_secondary))
            .border_r_1()
            .border_color(rgb(c.separator))
            .child(
                div()
                    .text_size(px(tokens.typography.heading))
                    .font_weight(FontWeight::SEMIBOLD)
                    .pb(px(tokens.space.sm))
                    .child("Powermove"),
            )
            .child(self.nav_button("home-nav-recents", "Recents", Section::Recents, tokens, cx))
            .child(self.nav_button("home-nav-all", "All Projects", Section::All, tokens, cx))
            .child(self.nav_button(
                "home-nav-trash",
                "Recently Deleted",
                Section::Deleted,
                tokens,
                cx,
            ))
            .child(div().flex_1())
            .child(div().text_size(px(11.)).text_color(rgb(c.faint)).child(
                if poster_capability().unavailable_reason().is_some() {
                    "Posters unavailable on Linux"
                } else {
                    "Posters unavailable"
                },
            ))
            .into_any_element()
    }

    fn header(
        &self,
        count: usize,
        tokens: &pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = &tokens.colors;
        let section = self.controller.query.section;
        let sort = self.controller.query.sort;
        let search = div()
            .id("home-search")
            .debug_selector(|| "home-search".into())
            .w(px(320.))
            .h(px(30.))
            .px(px(tokens.space.sm))
            .flex()
            .items_center()
            .rounded(px(tokens.radius.md))
            .bg(rgb(c.field))
            .border_1()
            .border_color(rgb(c.hairline))
            .child(self.search.clone())
            .into_any_element();
        let sort_label = sort.label();
        let next_sort = match sort {
            Sort::Recent => Sort::Name,
            Sort::Name => Sort::Recent,
        };
        let layout_label = if self.layout == Layout::Grid {
            "Grid"
        } else {
            "List"
        };
        div()
            .id("home-header")
            .debug_selector(|| "home-header".into())
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(tokens.space.sm))
            .px(px(tokens.space.xl))
            .py(px(tokens.space.md))
            .border_b_1()
            .border_color(rgb(c.separator))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens.space.md))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(tokens.typography.heading))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(section.title()),
                    )
                    .child(search)
                    .child(self.button(
                        "home-open-file",
                        "Open…",
                        tokens,
                        false,
                        cx,
                        |home, cx| home.pick_project_file(cx),
                    ))
                    .child(self.button(
                        "home-new-project",
                        "New Project",
                        tokens,
                        true,
                        cx,
                        |home, cx| home.begin_new_project(cx),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens.space.md))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(c.muted))
                            .child(format!(
                                "{count} {}",
                                if count == 1 { "project" } else { "projects" }
                            )),
                    )
                    .child(self.button(
                        "home-sort",
                        sort_label,
                        tokens,
                        false,
                        cx,
                        move |home, cx| home.set_sort(next_sort, cx),
                    ))
                    .child(self.button(
                        "home-layout",
                        layout_label,
                        tokens,
                        false,
                        cx,
                        move |home, cx| {
                            let layout = if home.layout == Layout::Grid {
                                Layout::List
                            } else {
                                Layout::Grid
                            };
                            home.set_layout(layout, cx);
                        },
                    )),
            )
            .into_any_element()
    }

    fn empty_state(&self, content: Content, tokens: &pm_design::Tokens) -> AnyElement {
        let c = &tokens.colors;
        let (title, line): (String, String) = match content {
            Content::Loading => (
                "Loading Projects".into(),
                "Reading your project library…".into(),
            ),
            Content::Unavailable { message, .. } => ("Projects Unavailable".into(), message.into()),
            Content::Empty(state) => (state.title.into(), state.detail),
            Content::Projects => ("Projects".into(), String::new()),
        };
        div()
            .w_full()
            .pt(px(tokens.space.section))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(tokens.space.sm))
            .child(
                div()
                    .text_size(px(tokens.typography.heading))
                    .text_color(rgb(c.secondary))
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(tokens.typography.body))
                    .text_color(rgb(c.muted))
                    .child(line),
            )
            .into_any_element()
    }

    fn grid(
        &self,
        rows: Vec<Row>,
        tokens: &pm_design::Tokens,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content_state = if self.library_waiting {
            Content::Loading
        } else {
            self.controller.content()
        };
        let children: Vec<AnyElement> = if rows.is_empty() {
            vec![self.empty_state(content_state, tokens)]
        } else {
            rows.into_iter()
                .map(|row| self.card(row, tokens, now, cx))
                .collect()
        };
        div()
            .id("home-project-grid")
            .debug_selector(|| "home-project-grid".into())
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(tokens.space.lg))
            .p(px(tokens.space.xl))
            .children(children)
            .into_any_element()
    }

    fn content(
        &self,
        rows: Vec<Row>,
        tokens: &pm_design::Tokens,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = &tokens.colors;
        let count = rows.len();
        div()
            .id("home-content")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(c.window))
            .child(self.header(count, tokens, cx))
            .child(
                div()
                    .id("home-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.grid(rows, tokens, now, cx)),
            )
            .children(self.controller.opening().map(|name| {
                div()
                    .px(px(tokens.space.xl))
                    .py(px(tokens.space.sm))
                    .text_size(px(12.))
                    .text_color(rgb(c.secondary))
                    .child(format!("Opening “{name}”…"))
                    .into_any_element()
            }))
            .children(self.notice.clone().map(|notice| {
                div()
                    .px(px(tokens.space.xl))
                    .py(px(tokens.space.sm))
                    .text_size(px(12.))
                    .text_color(rgb(c.secondary))
                    .child(notice)
                    .into_any_element()
            }))
            .children(self.delete_toast.clone().map(|toast| {
                div()
                    .absolute()
                    .bottom(px(tokens.space.xl))
                    .left_1_2()
                    .child(toast)
                    .into_any_element()
            }))
            .into_any_element()
    }
}

impl Drop for LinuxHome {
    fn drop(&mut self) {
        let port = std::mem::replace(&mut self.controller.port, KernelLibraryPort::inactive());
        port.abandon();
    }
}

impl Render for LinuxHome {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.activate_library(cx);
        self.poll_and_pump(cx);
        let tokens = pm_shell::scale().clone();
        let c = &tokens.colors;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as i64);
        let rows = self.controller.rows.clone();
        let sidebar = self.sidebar(&tokens, cx);
        let content = self.content(rows, &tokens, now, cx);
        div()
            .id("linux-home")
            .track_focus(&self.focus)
            .focusable()
            .size_full()
            .flex()
            .bg(rgb(c.window))
            .text_color(rgb(c.text))
            .child(sidebar)
            .child(content)
    }
}

pub(crate) fn poster_capability() -> crate::project_library_shared::PosterCapability {
    crate::project_library_shared::PosterCapability::platform()
}

impl Editor {
    pub(super) fn refresh_home_library(&mut self, cx: &mut Context<Self>) {
        if let Some(home) = self.home.as_ref().and_then(|home| home.upgrade()) {
            home.update(cx, |home, cx| home.refresh_if_visible(cx));
        }
    }

    /// Answer a prepared open's recovery question through Linux AlertHost. A
    /// dismissal forgets the prepared open; it never chooses recovery silently.
    pub(super) fn answer_prepared_recovery(&mut self, open: PreparedOpen, cx: &mut Context<Self>) {
        let Some(prepared) = crate::surfaces::recovery::PreparedRecovery::from_reply(
            &open.reply,
            &open.name,
            false,
            open.file.as_ref().map_or(true, |path| path.is_file()),
        ) else {
            self.message("The project could not be opened", cx);
            return;
        };
        let owner = self.window_ref();
        let handle = self.alert_host.show(&owner, prepared.alert.clone(), cx);
        let kernel = self.kernel.clone();
        let window_key = self.window_key;
        cx.spawn(async move |_this, cx| {
            let outcome = handle.answer.recv().await.ok().flatten();
            let call = outcome
                .map(|outcome| outcome.action)
                .and_then(|action| prepared.decision(action))
                .unwrap_or_else(|| prepared.forget());
            let reply = project::shell(&kernel, call).await;
            let _ = cx.update(|cx| {
                if let Ok(ShellReply::Opened { session, .. }) = reply {
                    routing::adopt_opened_session(window_key, session, open.new_window, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surfaces::library::controller::Command;
    use crate::surfaces::library::model::Snapshot;
    use gpui::{AppContext as _, TestAppContext, VisualTestContext, size};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    #[derive(Default)]
    struct FakeSheet {
        values: BTreeMap<String, String>,
        popups: BTreeMap<String, usize>,
        swatches: BTreeMap<String, (String, String)>,
        sender: Option<async_channel::Sender<SheetEvent>>,
    }

    struct RecordingOwner {
        next: Cell<u64>,
        sheets: RefCell<BTreeMap<SheetId, FakeSheet>>,
        events: RefCell<Vec<String>>,
        alerts: RefCell<Vec<async_channel::Sender<Option<AlertOutcome<bool>>>>>,
    }

    impl RecordingOwner {
        fn new() -> Self {
            Self {
                next: Cell::new(1),
                sheets: RefCell::new(BTreeMap::new()),
                events: RefCell::new(Vec::new()),
                alerts: RefCell::new(Vec::new()),
            }
        }

        fn events(&self) -> Vec<String> {
            self.events.borrow().clone()
        }

        fn set_text(&self, sheet: SheetId, id: &str, value: &str) {
            self.sheets
                .borrow_mut()
                .get_mut(&sheet)
                .unwrap()
                .values
                .insert(id.into(), value.into());
        }

        fn text(&self, sheet: SheetId, id: &str) -> String {
            self.sheets.borrow()[&sheet]
                .values
                .get(id)
                .cloned()
                .unwrap_or_default()
        }

        fn answer_alert(&self, index: usize, answer: bool) {
            self.alerts.borrow()[index]
                .try_send(Some(AlertOutcome {
                    action: answer,
                    suppressed: None,
                }))
                .unwrap();
        }

        fn set_swatch(&self, sheet: SheetId, id: &str, value: &str) {
            self.sheets
                .borrow_mut()
                .get_mut(&sheet)
                .unwrap()
                .swatches
                .entry(id.into())
                .and_modify(|(_, current)| *current = value.into());
        }
    }

    impl HomeOwner for RecordingOwner {
        fn window_key(&self) -> u64 {
            77
        }

        fn open_prepared(&self, open: PreparedOpen, _cx: &mut App) {
            self.events
                .borrow_mut()
                .push(format!("open-prepared:{}", open.name));
        }

        fn focus_project(&self, project: &str, _cx: &mut App) {
            self.events.borrow_mut().push(format!("focus:{project}"));
        }

        fn reveal(&self, path: &Path, _cx: &mut App) {
            self.events
                .borrow_mut()
                .push(format!("reveal:{}", path.display()));
        }

        fn open_project_file(&self, path: PathBuf, _cx: &mut App) {
            self.events
                .borrow_mut()
                .push(format!("open-file:{}", path.display()));
        }

        fn open_sheet(
            &self,
            blueprint: SheetBlueprint,
            _first: Option<&str>,
            _cx: &mut App,
        ) -> Result<OpenSheetHandle, SheetError> {
            blueprint.validate()?;
            let id = SheetId(self.next.get());
            self.next.set(id.0 + 1);
            let mut sheet = FakeSheet::default();
            for row in &blueprint.rows {
                match row {
                    SheetRowSpec::Text(row) => {
                        sheet.values.insert(row.id.clone(), row.value.clone());
                    }
                    SheetRowSpec::Number(row) => {
                        sheet.values.insert(row.id.clone(), row.value.clone());
                    }
                    SheetRowSpec::Pair(row) => {
                        sheet
                            .values
                            .insert(row.first.id.clone(), row.first.value.clone());
                        sheet
                            .values
                            .insert(row.second.id.clone(), row.second.value.clone());
                    }
                    SheetRowSpec::Editor(row) => {
                        sheet.values.insert(row.id.clone(), row.value.clone());
                    }
                    SheetRowSpec::Popup(row) => {
                        sheet.popups.insert(row.id.clone(), row.selected);
                    }
                    SheetRowSpec::Swatch(row) => {
                        sheet
                            .swatches
                            .insert(row.id.clone(), (row.value.clone(), row.value.clone()));
                    }
                    SheetRowSpec::Choice(_)
                    | SheetRowSpec::Heading(_)
                    | SheetRowSpec::Button(_) => {}
                }
            }
            let (sender, events) = async_channel::unbounded();
            sheet.sender = Some(sender);
            self.sheets.borrow_mut().insert(id, sheet);
            self.events
                .borrow_mut()
                .push(format!("open-sheet:{}", blueprint.title));
            Ok(OpenSheetHandle { id, events })
        }

        fn sheet_text(&self, sheet: SheetId, id: &str, _cx: &mut App) -> String {
            self.text(sheet, id)
        }

        fn sheet_popup(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<usize> {
            self.sheets.borrow()[&sheet].popups.get(id).copied()
        }

        fn sheet_swatch(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<String> {
            self.sheets.borrow()[&sheet]
                .swatches
                .get(id)
                .map(|(_, current)| current.clone())
        }

        fn sheet_changed_colour(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<String> {
            let (original, current) = self.sheets.borrow()[&sheet].swatches.get(id)?.clone();
            (original != current).then_some(current)
        }

        fn sheet_set_text(&self, sheet: SheetId, id: &str, value: &str, _cx: &mut App) {
            self.set_text(sheet, id, value);
        }

        fn sheet_select(&self, sheet: SheetId, id: &str, index: usize, _cx: &mut App) {
            self.sheets
                .borrow_mut()
                .get_mut(&sheet)
                .unwrap()
                .popups
                .insert(id.into(), index);
        }

        fn sheet_enable(&self, _sheet: SheetId, id: &str, enabled: bool, _cx: &mut App) {
            self.events
                .borrow_mut()
                .push(format!("enable:{id}:{enabled}"));
        }

        fn sheet_close(&self, sheet: SheetId, _cx: &mut App) {
            self.sheets.borrow_mut().remove(&sheet);
            self.events.borrow_mut().push("close-sheet".into());
        }

        fn sheets_notify(&self, _cx: &mut App) {}

        fn refresh_other_homes(&self, _cx: &mut App) {}

        fn alert_bool(
            &self,
            alert: crate::seams::alert::Alert<bool>,
            _cx: &mut App,
        ) -> Option<async_channel::Receiver<Option<AlertOutcome<bool>>>> {
            let (sender, receiver) = async_channel::unbounded();
            self.alerts.borrow_mut().push(sender);
            self.events
                .borrow_mut()
                .push(format!("alert:{}", alert.message));
            Some(receiver)
        }

        fn message(&self, message: String, _cx: &mut App) {
            self.events.borrow_mut().push(format!("message:{message}"));
        }
    }

    fn row(id: &str, name: &str, file: Option<PathBuf>) -> Row {
        Row {
            id: id.into(),
            name: name.into(),
            modified_ms: Some(1_000),
            deleted_ms: None,
            trashed: false,
            summary: None,
            file,
            edited: false,
            open: false,
        }
    }

    fn fixture(
        cx: &mut TestAppContext,
    ) -> (
        Entity<LinuxHome>,
        Rc<RecordingOwner>,
        mpsc::Receiver<crate::surfaces::library::controller::Request>,
        tempfile::TempDir,
    ) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let (port, requests) = KernelLibraryPort::queued();
        let owner = Rc::new(RecordingOwner::new());
        let home = cx.new(|cx| LinuxHome::new_with_port(port, profile, owner.clone(), cx));
        (home, owner, requests, temporary)
    }

    fn seed(cx: &mut TestAppContext, home: &Entity<LinuxHome>, rows: Vec<Row>) {
        cx.update(|cx| {
            home.update(cx, |home, _| {
                home.controller.snapshot = Snapshot {
                    recents: rows.iter().map(|row| row.id.clone()).collect(),
                    rows: rows.clone(),
                };
                home.controller.rows = rows;
                home.library_waiting = false;
            });
        });
    }

    fn update<R>(
        cx: &mut TestAppContext,
        home: &Entity<LinuxHome>,
        f: impl FnOnce(&mut LinuxHome, &mut Context<LinuxHome>) -> R,
    ) -> R {
        cx.update(|cx| home.update(cx, f))
    }

    // `#[gpui::test]` nests the whole test function inside a generated test.
    // In this already-large binary crate that expansion pushes rustc over its
    // default stack. Run the same dispatcher lifecycle without that nesting.
    fn run_gpui(test: fn(&mut TestAppContext)) {
        gpui::run_test(
            1,
            &[0],
            0,
            &mut |dispatcher, _seed| {
                let mut cx = gpui::TestAppContext::build(dispatcher.clone(), Some("linux-home"));
                let _entity_refcounts = cx.app.borrow().ref_counts_drop_handle();
                test(&mut cx);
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

    #[::core::prelude::v1::test]
    fn linux_home_host_flows_layout_and_capabilities() {
        assert!(matches!(
            poster_capability(),
            crate::project_library_shared::PosterCapability::Unavailable(_)
        ));
        assert!(poster_capability().unavailable_reason().is_some());
        let tokens = pm_shell::scale().clone();
        let card = tokens.radius.lg;
        let poster = tokens.radius.nested(card, tokens.space.sm);
        assert!((poster + tokens.space.sm - card).abs() < 0.01);

        run_gpui(search_dispatches_a_load_with_the_home_query_case);
        run_gpui(rename_opens_a_sheet_and_commits_its_current_text_case);
        run_gpui(trash_confirmation_is_required_before_the_command_is_sent_case);
        run_gpui(reveal_and_open_dispatch_through_the_linux_host_case);
        run_gpui(new_project_reads_the_sheet_fields_and_create_dispatches_case);
        run_gpui(cancelled_colour_restoration_is_the_created_colour_case);
        run_gpui(cancel_during_new_project_submission_keeps_the_sheet_case);
        run_gpui(empty_search_uses_the_controller_empty_state_case);
        run_gpui(home_refreshes_when_it_reappears_case);
        run_gpui(owner_adapter_delegates_sheets_window_key_and_alerts_case);
        run_gpui(production_home_starts_its_library_only_when_drawn_case);
        run_gpui(home_lays_out_sidebar_header_search_and_cards_headlessly_case);
    }

    fn search_dispatches_a_load_with_the_home_query_case(cx: &mut TestAppContext) {
        let (home, _owner, requests, _temporary) = fixture(cx);
        update(cx, &home, |home, cx| home.set_search("launch".into(), cx));
        let request = requests.try_recv().unwrap();
        assert!(matches!(request.command, Command::Load(query) if query.text == "launch"));
    }

    fn rename_opens_a_sheet_and_commits_its_current_text_case(cx: &mut TestAppContext) {
        let (home, owner, requests, temporary) = fixture(cx);
        seed(cx, &home, vec![row("p1", "Before", None)]);
        update(cx, &home, |home, cx| {
            home.menu_action("p1".into(), MenuAction::Rename, cx)
        });
        assert!(owner.events().contains(&"open-sheet:Rename Project".into()));
        let sheet = update(cx, &home, |home, _| home.rename_sheet.unwrap());
        owner.set_text(sheet, "name", "Renamed");
        let done = update(cx, &home, |home, cx| {
            home.rename_event(sheet, &SheetEvent::Action("apply".into()), cx)
        });
        assert!(done);
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Rename { id, name } if id == "p1" && name == "Renamed"
        ));
        assert!(owner.events().contains(&"close-sheet".into()));
        drop(temporary);
    }

    fn trash_confirmation_is_required_before_the_command_is_sent_case(cx: &mut TestAppContext) {
        let (home, owner, requests, _temporary) = fixture(cx);
        seed(cx, &home, vec![row("p1", "Launch Film", None)]);
        update(cx, &home, |home, cx| {
            home.menu_action("p1".into(), MenuAction::Trash, cx)
        });
        assert_eq!(owner.alerts.borrow().len(), 1);
        owner.answer_alert(0, false);
        cx.run_until_parked();
        assert!(requests.try_recv().is_err());

        update(cx, &home, |home, cx| {
            home.menu_action("p1".into(), MenuAction::Trash, cx)
        });
        assert_eq!(owner.alerts.borrow().len(), 2);
        owner.answer_alert(1, true);
        cx.run_until_parked();
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Trash(id) if id == "p1"
        ));
    }

    fn reveal_and_open_dispatch_through_the_linux_host_case(cx: &mut TestAppContext) {
        let (home, owner, requests, temporary) = fixture(cx);
        let file = temporary.path().join("Launch Film.pmv");
        std::fs::write(&file, b"project").unwrap();
        seed(
            cx,
            &home,
            vec![row("p1", "Launch Film", Some(file.clone()))],
        );
        update(cx, &home, |home, cx| {
            home.menu_action("p1".into(), MenuAction::Reveal, cx)
        });
        assert!(
            owner
                .events()
                .contains(&format!("reveal:{}", file.display()))
        );
        update(cx, &home, |home, cx| {
            home.menu_action("p1".into(), MenuAction::Open, cx)
        });
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Open(id) if id == "p1"
        ));
    }

    fn new_project_reads_the_sheet_fields_and_create_dispatches_case(cx: &mut TestAppContext) {
        let (home, owner, requests, _temporary) = fixture(cx);
        update(cx, &home, |home, cx| home.begin_new_project(cx));
        assert!(owner.events().contains(&"open-sheet:New Project".into()));
        let sheet = update(cx, &home, |home, _| home.new_project_sheet.unwrap());
        owner.set_text(sheet, "width", "1280");
        update(cx, &home, |home, cx| {
            home.new_project_event(
                sheet,
                &SheetEvent::Committed {
                    id: "width".into(),
                    value: "1280".into(),
                },
                cx,
            )
        });
        assert_eq!(owner.text(sheet, "height"), "720");
        update(cx, &home, |home, cx| {
            home.new_project_event(sheet, &SheetEvent::Action("create".into()), cx)
        });
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Create(project)
                if project.format.width == 1280 && project.format.height == 720
        ));
    }

    fn cancelled_colour_restoration_is_the_created_colour_case(cx: &mut TestAppContext) {
        let (home, owner, requests, _temporary) = fixture(cx);
        update(cx, &home, |home, cx| home.begin_new_project(cx));
        let sheet = update(cx, &home, |home, _| home.new_project_sheet.unwrap());
        let original = owner.sheets.borrow()[&sheet].swatches["background"]
            .0
            .clone();
        owner.set_swatch(sheet, "background", "#ff0000");
        update(cx, &home, |home, cx| {
            home.new_project_event(
                sheet,
                &SheetEvent::Changed {
                    id: "background".into(),
                    value: "#ff0000".into(),
                },
                cx,
            )
        });
        owner.set_swatch(sheet, "background", &original);
        update(cx, &home, |home, cx| {
            home.new_project_event(sheet, &SheetEvent::Action("create".into()), cx)
        });
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Create(project) if project.format.background == original
        ));
    }

    fn cancel_during_new_project_submission_keeps_the_sheet_case(cx: &mut TestAppContext) {
        let (home, owner, requests, _temporary) = fixture(cx);
        update(cx, &home, |home, cx| home.begin_new_project(cx));
        let sheet = update(cx, &home, |home, _| home.new_project_sheet.unwrap());
        update(cx, &home, |home, cx| {
            home.new_project_event(sheet, &SheetEvent::Action("create".into()), cx)
        });
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Create(_)
        ));
        assert!(owner.events().contains(&"enable:cancel:false".into()));
        assert!(!update(cx, &home, |home, cx| {
            home.new_project_event(sheet, &SheetEvent::Action("cancel".into()), cx)
        }));
        assert_eq!(
            update(cx, &home, |home, _| home.new_project_sheet),
            Some(sheet)
        );
        update(cx, &home, |home, cx| {
            home.controller.form.as_mut().unwrap().submitting = false;
            home.poll_and_pump(cx);
        });
        assert!(owner.events().contains(&"enable:cancel:true".into()));
    }

    fn empty_search_uses_the_controller_empty_state_case(cx: &mut TestAppContext) {
        let (home, _owner, _requests, _temporary) = fixture(cx);
        update(cx, &home, |home, cx| home.set_search("missing".into(), cx));
        let state = update(cx, &home, |home, _| {
            crate::surfaces::library::model::empty_state(&home.controller.query)
        });
        assert_eq!(state.title, "No matching projects");
        assert_eq!(state.detail, "Try a different name.");
    }

    fn home_refreshes_when_it_reappears_case(cx: &mut TestAppContext) {
        let (home, _owner, requests, _temporary) = fixture(cx);
        update(cx, &home, |home, _| home.library_started = true);
        update(cx, &home, |home, cx| home.set_visible(true, cx));
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Load(_)
        ));
        update(cx, &home, |home, cx| home.set_visible(false, cx));
        update(cx, &home, |home, cx| home.set_visible(true, cx));
        assert!(matches!(
            requests.try_recv().unwrap().command,
            Command::Load(_)
        ));
    }

    fn owner_adapter_delegates_sheets_window_key_and_alerts_case(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        let profile = temporary.path().join("profile");
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = crate::linux::audio::Audio::new().unwrap();
        let editor = cx.new(|cx| crate::linux::Editor::new(kernel, profile, fonts, audio, cx));
        let owner = EditorHomeOwner::new(editor.downgrade(), 7);
        assert_eq!(owner.window_key(), 7);

        let blueprint = SheetBlueprint {
            title: "Rename Project".into(),
            line: None,
            warning: None,
            wide: false,
            rows: vec![
                SheetRowSpec::Text(SheetTextRow {
                    id: "name".into(),
                    label: "Name".into(),
                    value: "Before".into(),
                    secure: false,
                    enabled: true,
                    edit: crate::seams::sheet::EditPolicy::CONTINUOUS,
                    note: None,
                }),
                SheetRowSpec::Button(SheetButtonSpec::action("apply", "Rename", true, false)),
            ],
            footer: vec!["apply".into()],
            footer_leading: None,
            sheet_keys: true,
        };
        let (sheet, text) = cx.update(|cx| {
            let open = owner.open_sheet(blueprint, Some("name"), cx).unwrap();
            owner.sheet_set_text(open.id, "name", "After", cx);
            let text = owner.sheet_text(open.id, "name", cx);
            owner.sheet_close(open.id, cx);
            (open.id, text)
        });
        assert_eq!(text, "After");
        let reopened = cx.update(|cx| {
            owner
                .open_sheet(
                    SheetBlueprint {
                        rows: vec![SheetRowSpec::Button(SheetButtonSpec::action(
                            "close", "Close", true, false,
                        ))],
                        footer: vec!["close".into()],
                        ..rename_blueprint_for_test()
                    },
                    None,
                    cx,
                )
                .unwrap()
                .id
        });
        assert_ne!(sheet, reopened);
        cx.update(|cx| {
            owner.sheet_close(reopened, cx);
            let alert = crate::seams::alert::Alert::new(
                "Move project to Trash?",
                "You can put it back later.",
                vec![
                    crate::seams::alert::Button::new("Cancel", false).cancel(),
                    crate::seams::alert::Button::new("Move to Trash", true).default(),
                ],
            );
            let answer = owner.alert_bool(alert, cx).unwrap();
            drop(answer);
        });
        actor.shutdown();
    }

    fn rename_blueprint_for_test() -> SheetBlueprint {
        SheetBlueprint {
            title: "Adapter".into(),
            line: None,
            warning: None,
            wide: false,
            rows: Vec::new(),
            footer: Vec::new(),
            footer_leading: None,
            sheet_keys: true,
        }
    }

    fn production_home_starts_its_library_only_when_drawn_case(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        let profile = temporary.path().join("profile");
        let recording: Rc<dyn HomeOwner> = Rc::new(RecordingOwner::new());
        let home = cx.new(|cx| LinuxHome::new(kernel, profile, recording, cx));
        cx.update(|cx| {
            home.update(cx, |home, cx| {
                assert!(!home.library_started);
                assert!(!home.library_waiting);
                home.activate_library(cx);
                assert!(home.library_started);
                assert!(home.library_waiting);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            home.update(cx, |home, _| assert!(!home.library_waiting));
        });
        actor.shutdown();
    }

    fn repaint(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    fn home_lays_out_sidebar_header_search_and_cards_headlessly_case(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let (port, _requests) = KernelLibraryPort::queued();
        let owner = Rc::new(RecordingOwner::new());
        let profile = temporary.path().join("profile");
        let (home, vcx) =
            cx.add_window_view(move |_, cx| LinuxHome::new_with_port(port, profile, owner, cx));
        let mut vcx = vcx.clone();
        vcx.simulate_resize(size(px(1100.), px(720.)));
        seed(cx, &home, vec![row("p1", "Launch Film", None)]);
        vcx.update(|_, cx| {
            let _ = home.update(cx, |home, cx| {
                home.pump(cx);
            });
        });
        repaint(&mut vcx);

        let sidebar = vcx.debug_bounds("home-sidebar").expect("sidebar painted");
        let header = vcx.debug_bounds("home-header").expect("header painted");
        let search = vcx.debug_bounds("home-search").expect("search painted");
        let grid = vcx.debug_bounds("home-project-grid").expect("grid painted");
        let card = vcx.debug_bounds("home-card-p1").expect("card painted");
        assert!((f32::from(sidebar.size.width) - 188.).abs() < 1.);
        assert!(f32::from(search.size.width) >= 319.);
        assert!(
            f32::from(header.origin.x) >= f32::from(sidebar.origin.x + sidebar.size.width) - 1.
        );
        assert!(f32::from(card.origin.x) >= f32::from(grid.origin.x));
        assert!(f32::from(card.size.width) >= 235.);
    }
}
