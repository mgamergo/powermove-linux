//! Linux Home/project library surface over the shared library controller.

use super::project;
use crate::platform::{PickKind, PlatformIo};
use crate::seams::alert::AlertOutcome;
use crate::seams::sheet::{
    OpenSheetHandle, SheetBlueprint, SheetButtonSpec, SheetError, SheetEvent, SheetId,
    SheetRowSpec, SheetTextRow, SizeEditDecision, size_edit_decision,
};
use crate::surfaces::library::controller::{Content, HostEffect, LibraryController};
use crate::surfaces::library::kernel::KernelLibraryPort;
use crate::surfaces::library::model::{Layout, MenuAction, Query, Row, Section, Sort, ago};
use crate::surfaces::new_project;
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text};
use pm_kernel::KernelHandle;
use pm_kernel::session::ShellReply;
use pm_shell::kit::{self, Button, Kit, Recipes, editing_edge, ink, well_edge};
use pm_shell::motion::Motion;
use pm_shell::symbol::Weight;
use pm_shell::text_input::{TextEvent, TextInput, TextInputKind, TextInputView};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

const CARD_WIDTH: f32 = 240.;
const CARD_MIN_WIDTH: f32 = 210.;
const SEARCH_MAX_WIDTH: f32 = 360.;
const MORE_BUTTON_SIZE: f32 = 26.;
const PRESET_COUNT: usize = pm_builtins::RESOLUTIONS.len();

#[derive(Clone, Debug, PartialEq, Eq)]
enum HomeMenu {
    Sort,
    Card(String),
}

/// What Home needs from the Linux editor window that owns it.
pub(crate) trait HomeOwner {
    fn window_key(&self) -> u64;
    fn open_prepared(&self, open: PreparedOpen, cx: &mut App);
    fn focus_project(&self, project: &str, cx: &mut App);
    fn reveal(&self, path: &Path, cx: &mut App);
    fn open_project_file(&self, path: PathBuf, cx: &mut App);
    /// File ▸ Import….
    fn import_media(&self, cx: &mut App);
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
    /// Media the project was created for.
    pub import: Option<crate::media_import::HomeImport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HomePreferences {
    section: Section,
    sort: Sort,
    layout: Layout,
}

impl Default for HomePreferences {
    fn default() -> Self {
        Self {
            section: Section::Recents,
            sort: Sort::default(),
            layout: Layout::default(),
        }
    }
}

fn section_key(section: Section) -> &'static str {
    match section {
        Section::Recents => "recents",
        Section::All => "all",
        Section::Deleted => "trash",
    }
}

fn section_from_key(key: &str) -> Section {
    match key {
        "trash" => Section::Deleted,
        "all" => Section::All,
        _ => Section::Recents,
    }
}

fn section_title(section: Section) -> &'static str {
    match section {
        Section::Recents => "Recents",
        Section::All => "All Projects",
        Section::Deleted => "Trash",
    }
}

fn menu_action_label(action: MenuAction) -> &'static str {
    match action {
        MenuAction::Reveal => "Show in Files",
        other => other.label(),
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
            .map(section_from_key)
            .unwrap_or(Section::Recents),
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
        "section": section_key(preferences.section),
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
    motion: Motion<u64>,
    open_menu: Option<HomeMenu>,
    dismissed_menu: Option<HomeMenu>,
    suppress_menu_click: Option<HomeMenu>,
    notice: Option<String>,
    new_project_sheet: Option<SheetId>,
    /// Media the New Project sheet's project is for.
    import: Option<crate::media_import::HomeImport>,
    rename_sheet: Option<SheetId>,
    delete_toast: Option<Entity<crate::action_toast::ToastView>>,
    layout: Layout,
    kernel: Option<KernelHandle>,
    library_started: bool,
    library_waiting: bool,
    home_visible: bool,
    pub(crate) poster_engine: Option<Arc<dyn pm_engine_service::runtime::EngineHost>>,
    posters: std::collections::HashMap<String, (Option<i64>, Option<Arc<Image>>)>,
    poster_pending: Option<(String, bool)>,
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
        cx.on_release(|home, cx| home.release_posters(cx)).detach();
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
                match event {
                    TextEvent::Changed(text) => {
                        let _ = this.update(cx, |home, cx| home.set_search(text, cx));
                    }
                    TextEvent::Cancelled => {
                        let _ = this.update(cx, |home, cx| home.clear_search_input(cx));
                    }
                    _ => {}
                }
            }
        })
        .detach();
        Self {
            owner,
            controller,
            profile,
            search,
            focus: cx.focus_handle().tab_stop(true),
            motion: Motion::default(),
            open_menu: None,
            dismissed_menu: None,
            suppress_menu_click: None,
            notice: None,
            new_project_sheet: None,
            import: None,
            rename_sheet: None,
            delete_toast: None,
            layout: preferences.layout,
            kernel,
            library_started: false,
            library_waiting: false,
            home_visible: false,
            poster_engine: None,
            posters: Default::default(),
            poster_pending: None,
        }
    }

    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn menu_trigger_down(&mut self, target: HomeMenu) {
        self.suppress_menu_click =
            (self.dismissed_menu.as_ref() == Some(&target)).then_some(target);
    }

    fn toggle_menu(
        &mut self,
        target: HomeMenu,
        select_card: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.suppress_menu_click.take().as_ref() == Some(&target) {
            return;
        }
        self.open_menu = if self.open_menu.as_ref() == Some(&target) {
            None
        } else {
            if let Some(id) = select_card {
                let _ = self.controller.select(id);
            }
            Some(target)
        };
        cx.notify();
    }

    pub(crate) fn clear_search_input(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| input.set_value("", cx));
        self.set_search(String::new(), cx);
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

    pub(crate) fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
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

    /// A project with the default format, for media brought to Home. When it
    /// can't be made, the sheet stays up and its Create button tries again.
    pub(crate) fn create_for_import(
        &mut self,
        import: crate::media_import::HomeImport,
        cx: &mut Context<Self>,
    ) {
        let owner = self.owner.window_key().to_string();
        let default = crate::project_library_shared::default_format();
        if self.controller.begin_new(owner, None, &default).is_err() {
            self.show_notice("Finish the sheet that is already open first.".into(), cx);
            return;
        }
        self.import = Some(import);
        self.pump(cx);
        if self.controller.create().is_err() {
            self.notice = Some("The project couldn’t be created.".into());
        }
        self.sync_new_project_buttons(cx);
        cx.notify();
    }

    pub(crate) fn create_from(
        &mut self,
        project: new_project::NewProject,
        media: crate::new_from_media::Media,
        cx: &mut Context<Self>,
    ) {
        if self.controller.create_named(project).is_err() {
            self.notice = Some("The project couldn’t be created.".into());
            cx.notify();
            return;
        }
        self.import = Some(crate::media_import::HomeImport::from_dropped_paths(media.paths));
        self.pump(cx);
        cx.notify();
    }

    pub(crate) fn say(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.notice = text;
        cx.notify();
    }

    pub(crate) fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(text);
        cx.notify();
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
        if !visible && self.home_visible {
            self.release_posters(cx);
        }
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
                    let import = self.import.take().filter(|_| created);
                    self.owner.open_prepared(
                        PreparedOpen {
                            reply,
                            name,
                            file,
                            new_window,
                            created,
                            import,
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
            footer: vec!["cancel".into(), "apply".into()],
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
                SheetEvent::Action(id) if id == "output" || id == "masteringPeak" => {
                    let output = self.owner.sheet_popup(sheet, "output", cx);
                    let peak = self.owner.sheet_popup(sheet, "masteringPeak", cx);
                    if let Some((output, peak)) = output.zip(peak) {
                        let _ = form.choose_output(output, peak);
                        self.owner.sheet_enable(sheet, "masteringPeak", form.output.hdr(), cx);
                    }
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
            self.import = None;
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
        let (verb, at) = if row.trashed {
            ("Deleted", row.deleted_ms.or(row.modified_ms))
        } else {
            ("Edited", row.modified_ms)
        };
        let replacement = format!("{verb} {}", format_local_time(at, now, repeated));
        facts.replacen(&format!("{verb} {}", ago(at, now)), &replacement, 1)
    }

    fn card_menu_popup(
        &self,
        row: &Row,
        kit: &Kit,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let items = crate::surfaces::library::model::context_menu(row);
        let row_id = row.id.clone();
        let mut menu = kit
            .menu()
            .id(SharedString::from(format!("home-card-menu-{}", row.id)))
            .debug_selector({
                let id = row.id.clone();
                move || format!("home-card-menu-{id}")
            })
            .min_w(px(184.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|home, _, _, cx| {
                home.dismissed_menu = home.open_menu.take();
                cx.notify();
            }));
        for (idx, item) in items.into_iter().enumerate() {
            match item {
                None => {
                    menu = menu.child(kit.separator().my(px(t.space.xs)).mx(px(t.space.sm)));
                }
                Some(action) => {
                    let label = menu_action_label(action);
                    let destructive = matches!(
                        action,
                        MenuAction::Trash | MenuAction::DeleteImmediately
                    );
                    let id = row_id.clone();
                    let row_key = kit::key(&format!("home-menu-{}-{idx}", row.id));
                    let item_el = kit
                        .wash(
                            kit.menu_row(
                                format!("home-menu-item-{}-{idx}", row.id),
                                label,
                                None,
                                None,
                            )
                            .rounded(px(t.radius.nested(t.radius.lg, t.space.xs)))
                            .when(destructive, |d| d.text_color(rgb(t.colors.danger)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |home, _, _, cx| {
                                cx.stop_propagation();
                                home.open_menu = None;
                                home.menu_action(id.clone(), action, cx);
                            })),
                            row_key,
                            t.radius.nested(t.radius.lg, t.space.xs),
                        );
                    menu = menu.child(item_el);
                }
            }
        }
        deferred(anchored().snap_to_window().child(menu))
            .priority(3)
            .into_any_element()
    }

    fn release_posters(&mut self, cx: &mut App) {
        for (_, (_, image)) in self.posters.drain() {
            if let Some(image) = image {
                ImageSource::from(image).remove_asset(cx);
            }
        }
        if let Some((_, invalidated)) = &mut self.poster_pending {
            *invalidated = true;
        }
    }

    pub fn poster_written(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some((_, Some(image))) = self.posters.remove(id) {
            ImageSource::from(image).remove_asset(cx);
        }
        if let Some((pending, invalidated)) = &mut self.poster_pending
            && pending == id
        {
            *invalidated = true;
        }
        cx.notify();
    }

    pub fn poster_forgotten(&mut self, id: &str, cx: &mut Context<Self>) {
        self.poster_written(id, cx);
    }

    fn load_next_poster(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        if !self.home_visible || self.poster_pending.is_some() {
            return;
        }
        let (Some(engine), Some(kernel)) = (self.poster_engine.clone(), self.kernel.clone()) else {
            return;
        };
        let Some(row) = rows
            .iter()
            .find(|row| {
                self.posters
                    .get(&row.id)
                    .is_none_or(|(stamp, _)| *stamp != row.modified_ms)
            })
            .cloned()
        else {
            return;
        };
        let profile = self.profile.clone();
        let id = row.id.clone();
        let modified = row.modified_ms;
        self.poster_pending = Some((id.clone(), false));
        cx.spawn(async move |this, cx| {
            let image =
                cx.background_executor()
                    .spawn(async move {
                        crate::poster::thumbnail(engine.as_ref(), &kernel, &profile, &row)
                    })
                    .await;
            let _ = this.update(cx, |home, cx| {
                if let Some((_, false)) = home.poster_pending.take()
                    && let Some((_, Some(previous))) = home.posters.insert(id, (modified, image))
                {
                    ImageSource::from(previous).remove_asset(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn poster_surface(
        &self,
        row: &Row,
        kit: &Kit,
        inner_radius: f32,
        small: bool,
    ) -> AnyElement {
        let t = &kit.t;
        let c = &t.colors;
        match self.posters.get(&row.id) {
            Some((_, Some(image))) => {
                let (w, h) = row.dimensions().unwrap_or((16, 9));
                let aspect = w.max(1) as f32 / h.max(1) as f32;
                let fills = (aspect / (16. / 9.) - 1.).abs() < 0.04;
                div()
                    .debug_selector({
                        let id = row.id.clone();
                        move || format!("home-poster-{id}")
                    })
                    .size_full()
                    .bg(rgb(c.viewer))
                    .child(
                        img(image.clone())
                            .size_full()
                            .object_fit(if fills {
                                ObjectFit::Cover
                            } else {
                                ObjectFit::Contain
                            })
                            .when(fills, |p| p.rounded(px(inner_radius))),
                    )
                    .into_any_element()
            }
            _ => {
                let dim_text = row
                    .dimensions()
                    .map(|(w, h)| format!("{w}×{h}"));
                div()
                    .debug_selector({
                        let id = row.id.clone();
                        move || format!("home-poster-{id}")
                    })
                    .size_full()
                    .bg(rgb(c.viewer))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(t.space.xs))
                    .child(kit.symbol(
                        "film",
                        if small {
                            t.metrics.symbol_inline
                        } else {
                            t.metrics.symbol_action
                        },
                        Weight::Regular,
                        c.faint,
                    ))
                    .when(!small, |d| {
                        d.children(dim_text.map(|dims| {
                            div()
                                .text_role(t, Text::Caption)
                                .font_features(kit::tabular())
                                .text_color(rgb(c.faint))
                                .child(dims)
                        }))
                    })
                    .into_any_element()
            }
        }
    }

    fn card(
        &self,
        row: Row,
        card_width: f32,
        kit: &Kit,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let c = &t.colors;
        let selected = self.controller.selected.as_deref() == Some(row.id.as_str());
        let menu_open = self.open_menu.as_ref() == Some(&HomeMenu::Card(row.id.clone()));
        let hover_key = kit::key(&format!("home-card-{}", row.id));
        let over = kit.hovered(hover_key);
        let reveal = if menu_open { 1. } else { over.clamp(0., 1.) };

        // 4px frame with concentric corners: outer 16px, inner 12px.
        let frame_pad = t.space.xs;
        let outer_radius = t.radius.xl;
        let inner_radius = t.radius.nested(outer_radius, frame_pad);
        let inner_w = (card_width - 2. * frame_pad).max(1.);
        let inner_h = (inner_w * 9. / 16.).round();

        let title = row.title();
        let facts = self.facts(&row, now);
        let open_id = row.id.clone();
        let right_click_id = row.id.clone();
        let more_id = row.id.clone();

        let more_button = (reveal > 0.01).then(|| {
            div()
                .id(SharedString::from(format!("home-more-{}", row.id)))
                .debug_selector({
                    let id = row.id.clone();
                    move || format!("home-more-{id}")
                })
                .absolute()
                .top(px(t.space.md))
                .right(px(t.space.md))
                .size(px(MORE_BUTTON_SIZE))
                .rounded_full()
                .bg(ink(c.media_badge, if menu_open { 0.72 } else { 0.55 }))
                .hover_style(move |s| s.bg(ink(c.media_badge, 0.72)))
                .opacity(reveal)
                .flex()
                .items_center()
                .justify_center()
                .role(Role::Button)
                .aria_label(format!("More actions for {title}"))
                .tooltip(kit.tooltip("More"))
                .cursor_pointer()
                .child(kit.symbol(
                    "ellipsis",
                    t.metrics.symbol_panel,
                    Weight::Semibold,
                    c.white,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener({
                        let more_id = more_id.clone();
                        move |home, _, _, cx| {
                            cx.stop_propagation();
                            home.menu_trigger_down(HomeMenu::Card(more_id.clone()));
                        }
                    }),
                )
                .on_click(cx.listener(move |home, _, _, cx| {
                    cx.stop_propagation();
                    home.toggle_menu(HomeMenu::Card(more_id.clone()), Some(&more_id), cx);
                }))
                .when(menu_open, |btn| {
                    btn.child(
                        div()
                            .absolute()
                            .top(px(MORE_BUTTON_SIZE + t.space.xs))
                            .right_0()
                            .child(self.card_menu_popup(&row, kit, cx)),
                    )
                })
        });

        let dark = t.scheme == pm_design::Scheme::Dark;
        let frame_bg = if selected {
            ink(c.text, t.translucency.selected)
        } else if over > 0.01 {
            ink(c.text, t.translucency.hover + 0.03 * over)
        } else {
            ink(c.text, t.translucency.hover)
        };
        let (ring_width, ring_alpha) = if selected {
            (2., 0.72)
        } else if over > 0.01 {
            (1., 0.14 + 0.16 * over)
        } else {
            (0.5, 0.10)
        };

        let poster_frame = div()
            .relative()
            .w_full()
            .p(px(frame_pad))
            .corner(t, outer_radius)
            .bg(frame_bg)
            .shadow(vec![BoxShadow {
                color: ink(if selected || !dark { c.text } else { c.white }, ring_alpha).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(ring_width),
                inset: true,
            }])
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(inner_h))
                    .corner(t, inner_radius)
                    .overflow_hidden()
                    .bg(rgb(c.viewer))
                    .child(self.poster_surface(&row, kit, inner_radius, false))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(inner_radius))
                            .shadow(vec![BoxShadow {
                                color: ink(if dark { c.white } else { c.black }, 0.08).into(),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(0.),
                                spread_radius: px(0.5),
                                inset: true,
                            }]),
                    )
                    .children(more_button),
            );

        let caption = div()
            .flex()
            .flex_col()
            .gap(px(t.space.hair))
            .px(px(frame_pad))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_role(t, Text::Label)
                            .text_color(rgb(c.text))
                            .child(title.clone()),
                    )
                    .children(row.open.then(|| {
                        div()
                            .flex_none()
                            .size(px(t.metrics.status_dot))
                            .rounded_full()
                            .bg(rgb(c.accent))
                    })),
            )
            .child(
                div()
                    .truncate()
                    .text_role(t, Text::Caption)
                    .font_features(kit::tabular())
                    .text_color(rgb(c.muted))
                    .child(facts),
            );

        let card = div()
            .id(SharedString::from(format!("home-card-{}", row.id)))
            .debug_selector(|| format!("home-card-{}", row.id))
            .role(Role::ListItem)
            .aria_label(title)
            .aria_selected(selected)
            .flex()
            .flex_col()
            .gap(px(t.space.md))
            .w(px(card_width))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |home, _, _, cx| {
                    cx.stop_propagation();
                    let _ = home.controller.select(&right_click_id);
                    home.open_menu = Some(HomeMenu::Card(right_click_id.clone()));
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |home, event: &ClickEvent, _, cx| {
                home.open_menu = None;
                let _ = home.controller.select(&open_id);
                if event.click_count() >= 2 {
                    let _ = home
                        .controller
                        .double_click(&open_id, event.modifiers().alt);
                }
                home.pump(cx);
            }))
            .child(poster_frame)
            .child(caption);
        kit.track_hover(card, hover_key).into_any_element()
    }

    fn list_row(
        &self,
        row: Row,
        kit: &Kit,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let c = &t.colors;
        let selected = self.controller.selected.as_deref() == Some(row.id.as_str());
        let menu_open = self.open_menu.as_ref() == Some(&HomeMenu::Card(row.id.clone()));
        let hover_key = kit::key(&format!("home-row-{}", row.id));
        let over = kit.hovered(hover_key);
        let title = row.title();
        let modified = if row.trashed {
            format_local_time(row.deleted_ms.or(row.modified_ms), now, false)
        } else {
            format_local_time(row.modified_ms, now, false)
        };
        let duration = row.length().unwrap_or_else(|| "—".into());
        let dims = row
            .dimensions()
            .map(|(w, h)| format!("{w}×{h}"))
            .unwrap_or_else(|| "—".into());
        let open_id = row.id.clone();
        let right_click_id = row.id.clone();
        let more_id = row.id.clone();
        let row_h = t.metrics.form_row; // 40px (within 36-44px)
        let thumb_h = row_h - t.space.lg; // 28px
        let thumb_w = (thumb_h * 16. / 9.).round();

        let more = div()
            .id(SharedString::from(format!("home-row-more-{}", row.id)))
            .relative()
            .flex_none()
            .w(px(t.metrics.control))
            .h(px(t.metrics.control))
            .rounded(px(t.radius.sm))
            .flex()
            .items_center()
            .justify_center()
            .role(Role::Button)
            .aria_label(format!("More actions for {title}"))
            .when(over > 0.01 || selected || menu_open, |d| {
                d.cursor_pointer()
                    .hover_style(|s| s.bg(ink(c.text, t.translucency.hover)))
                    .child(kit.symbol(
                        "ellipsis",
                        t.metrics.symbol_panel,
                        Weight::Medium,
                        if menu_open { c.text } else { c.secondary },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let more_id = more_id.clone();
                            move |home, _, _, cx| {
                                cx.stop_propagation();
                                home.menu_trigger_down(HomeMenu::Card(more_id.clone()));
                            }
                        }),
                    )
                    .on_click(cx.listener(move |home, _, _, cx| {
                        cx.stop_propagation();
                        home.toggle_menu(HomeMenu::Card(more_id.clone()), Some(&more_id), cx);
                    }))
            })
            .when(menu_open, |btn| {
                btn.child(
                    div()
                        .absolute()
                        .top(px(t.metrics.control + t.space.xs))
                        .right_0()
                        .child(self.card_menu_popup(&row, kit, cx)),
                )
            });

        let row_el = div()
            .id(SharedString::from(format!("home-card-{}", row.id)))
            .debug_selector(|| format!("home-card-{}", row.id))
            .role(Role::ListItem)
            .aria_label(title.clone())
            .aria_selected(selected)
            .flex()
            .items_center()
            .gap(px(t.space.lg))
            .w_full()
            .h(px(row_h))
            .px(px(t.space.md))
            .my(px(t.metrics.list_gap / 2.))
            .rounded(px(t.radius.md))
            .when(selected, |d| d.bg(rgb(c.selected_fill)))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |home, _, _, cx| {
                    cx.stop_propagation();
                    let _ = home.controller.select(&right_click_id);
                    home.open_menu = Some(HomeMenu::Card(right_click_id.clone()));
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |home, event: &ClickEvent, _, cx| {
                home.open_menu = None;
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
                    .flex_none()
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded(px(t.radius.xs))
                    .overflow_hidden()
                    .bg(rgb(c.viewer))
                    .child(self.poster_surface(&row, kit, t.radius.xs, true)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_role(t, Text::Label)
                            .text_color(rgb(c.text))
                            .child(title),
                    )
                    .children(row.open.then(|| {
                        div()
                            .flex_none()
                            .size(px(t.metrics.status_dot))
                            .rounded_full()
                            .bg(rgb(c.accent))
                    }))
                    .children(row.edited.then(|| {
                        div()
                            .flex_none()
                            .text_role(t, Text::Caption)
                            .text_color(rgb(c.muted))
                            .child("Edited")
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(140.))
                    .truncate()
                    .text_role(t, Text::Caption)
                    .font_features(kit::tabular())
                    .text_color(rgb(c.muted))
                    .child(modified),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(72.))
                    .truncate()
                    .text_role(t, Text::Caption)
                    .font_features(kit::tabular())
                    .text_color(rgb(c.muted))
                    .child(duration),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(100.))
                    .truncate()
                    .text_role(t, Text::Caption)
                    .font_features(kit::tabular())
                    .text_color(rgb(c.muted))
                    .child(dims),
            )
            .child(more);

        if selected {
            kit.track_hover(row_el, hover_key).into_any_element()
        } else {
            kit.wash(row_el, hover_key, t.radius.md).into_any_element()
        }
    }

    fn nav_button(
        &self,
        id: &'static str,
        symbol: &'static str,
        label: &'static str,
        section: Section,
        kit: &Kit,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let c = &t.colors;
        let active = self.controller.query.section == section;
        let row_key = kit::key(id);
        let row = div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(active)
            .h(px(t.metrics.row))
            .px(px(t.space.md))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t.space.md))
            .rounded(px(t.radius.md))
            .when(active, |d| d.bg(rgb(c.selected_fill)))
            .text_role(t, if active { Text::Label } else { Text::Body })
            .text_color(rgb(if active { c.text } else { c.secondary }))
            .cursor_pointer()
            .on_click(cx.listener(move |home, _, _, cx| {
                home.open_menu = None;
                home.set_section(section, cx);
            }))
            .child(kit.symbol(
                symbol,
                t.metrics.symbol_panel,
                Weight::Regular,
                if active { c.text } else { c.muted },
            ))
            .child(div().flex_1().min_w_0().truncate().child(label));
        if active {
            row.into_any_element()
        } else {
            kit.wash(row, row_key, t.radius.md).into_any_element()
        }
    }

    fn sidebar(&self, kit: &Kit, cx: &mut Context<Self>) -> AnyElement {
        let t = &kit.t;
        div()
            .id("home-sidebar")
            .debug_selector(|| "home-sidebar".into())
            .w(px(t.metrics.sidebar))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(t.metrics.list_gap))
            .px(px(t.space.md))
            .py(px(t.space.md))
            .bg(rgb(t.colors.window))
            .child(self.nav_button(
                "home-nav-recents",
                "clock.fill",
                "Recents",
                Section::Recents,
                kit,
                cx,
            ))
            .child(self.nav_button(
                "home-nav-all",
                "square.grid.2x2",
                "All Projects",
                Section::All,
                kit,
                cx,
            ))
            .child(self.nav_button(
                "home-nav-trash",
                "trash",
                "Trash",
                Section::Deleted,
                kit,
                cx,
            ))
            .child(div().flex_1())
            .into_any_element()
    }

    fn sort_menu_popup(&self, kit: &Kit, cx: &mut Context<Self>) -> AnyElement {
        let t = &kit.t;
        let current = self.controller.query.sort;
        let row_radius = t.radius.nested(t.radius.lg, t.space.xs);
        let item = |sort: Sort, id: &'static str| {
            let key = kit::key(id);
            let active = current == sort;
            let check_color = t.colors.text;
            let row = div()
                .id(id)
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(t.space.sm))
                .h(px(t.metrics.row))
                .pl(px(t.space.sm))
                .pr(px(t.space.md))
                .rounded(px(row_radius))
                .role(Role::MenuItem)
                .aria_label(sort.label())
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(t.metrics.symbol_inline))
                        .h(px(t.metrics.symbol_inline))
                        .when(active, |d| {
                            d.child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        let w = f32::from(bounds.size.width);
                                        let h = f32::from(bounds.size.height);
                                        let at = |x: f32, y: f32| {
                                            bounds.origin + point(px(x * w), px(y * h))
                                        };
                                        let mut path = PathBuilder::stroke(px(1.5));
                                        path.move_to(at(0.18, 0.52));
                                        path.line_to(at(0.42, 0.76));
                                        path.line_to(at(0.84, 0.24));
                                        if let Ok(built) = path.build() {
                                            window.paint_path(built, rgb(check_color));
                                        }
                                    },
                                )
                                .size_full(),
                            )
                        }),
                )
                .child(div().flex_1().min_w_0().truncate().child(sort.label()))
                .on_click(cx.listener(move |home, _, _, cx| {
                    cx.stop_propagation();
                    home.open_menu = None;
                    home.set_sort(sort, cx);
                }));
            kit.wash(row, key, row_radius)
        };
        let menu = kit
            .menu()
            .id("home-sort-menu")
            .debug_selector(|| "home-sort-menu".into())
            .min_w(px(176.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|home, _, _, cx| {
                home.dismissed_menu = home.open_menu.take();
                cx.notify();
            }))
            .child(item(Sort::Recent, "home-sort-recent"))
            .child(item(Sort::Name, "home-sort-name"));
        deferred(anchored().snap_to_window().child(menu))
            .priority(3)
            .into_any_element()
    }

    fn view_switch(&self, kit: &Kit, cx: &mut Context<Self>) -> AnyElement {
        let t = &kit.t;
        let (c, m) = (&t.colors, &t.metrics);
        let seg_h = m.control - 2. * m.pill_inset;
        let seg = |id: &'static str, symbol: &'static str, tip: &'static str, layout: Layout| {
            let active = self.layout == layout;
            let k = kit::key(id);
            let el = div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::RadioButton)
                .aria_label(tip)
                .aria_selected(active)
                .tooltip(kit.tooltip(tip))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(30.))
                .h(px(seg_h))
                .rounded(px(m.segment_radius))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(c.raised)).elevated(t, Elevation::Raised))
                .child(kit.symbol(
                    symbol,
                    m.symbol_panel,
                    Weight::Regular,
                    if active { c.text } else { c.secondary },
                ))
                .on_click(cx.listener(move |home, _, _, cx| {
                    home.open_menu = None;
                    home.set_layout(layout, cx);
                }));
            if active {
                el.into_any_element()
            } else {
                kit.wash(el, k, m.segment_radius).into_any_element()
            }
        };
        div()
            .id("home-layout")
            .debug_selector(|| "home-layout".into())
            .role(Role::RadioGroup)
            .aria_label("Project layout")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(m.pill_inset))
            .p(px(m.pill_inset))
            .h(px(m.control))
            .rounded(px(m.pill_radius))
            .bg(ink(c.text, t.translucency.hover))
            .child(seg("home-layout-grid", "square.grid.2x2", "Grid View", Layout::Grid))
            .child(seg("home-layout-list", "list.bullet", "List View", Layout::List))
            .into_any_element()
    }

    fn header(
        &self,
        count: usize,
        sheet_width: f32,
        kit: &Kit,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let (c, m) = (&t.colors, &t.metrics);
        let section = self.controller.query.section;
        let sort = self.controller.query.sort;
        let search_focused = self.search.read(cx).is_editing_in(window);
        let search_empty = self.controller.query.text.is_empty();
        let search_w = if sheet_width > 0. {
            (sheet_width - 520.).clamp(320., SEARCH_MAX_WIDTH)
        } else {
            320.
        };
        let search_entity = self.search.clone();
        let search = div()
            .id("home-search")
            .debug_selector(|| "home-search".into())
            .w(px(search_w))
            .h(px(m.nav_row))
            .px(px(t.space.md))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t.space.sm))
            .rounded(px(m.control_radius))
            .bg(rgb(c.field))
            .shadow(if search_focused {
                editing_edge(t)
            } else {
                well_edge(t)
            })
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                search_entity.update(cx, |input, cx| input.focus_input(window, cx));
            })
            .child(kit.symbol(
                "magnifyingglass",
                m.symbol_inline,
                Weight::Medium,
                c.muted,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(self.search.clone()),
            )
            .when(search_empty && !search_focused, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_role(t, Text::Caption)
                        .text_color(rgb(c.faint))
                        .child("Ctrl+F"),
                )
            })
            .when(!search_empty, |d| {
                d.child(
                    div()
                        .id("home-search-clear")
                        .flex_none()
                        .size(px(18.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover_style(|s| s.bg(ink(c.text, t.translucency.hover)))
                        .child(kit.symbol("xmark", 10., Weight::Medium, c.muted))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|home, _, _, cx| {
                            home.clear_search_input(cx);
                        })),
                )
            });

        let sort_open = self.open_menu == Some(HomeMenu::Sort);
        let sort_btn = div()
            .relative()
            .child(
                kit.button(
                    "home-sort",
                    sort.label(),
                    Button::Quiet,
                    Some("arrow.up.arrow.down"),
                    Some("chevron.down"),
                )
                .debug_selector(|| "home-sort".into())
                .cursor_pointer()
                .when(sort_open, |d| d.bg(ink(c.text, t.translucency.selected)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|home, _, _, cx| {
                        cx.stop_propagation();
                        home.menu_trigger_down(HomeMenu::Sort);
                    }),
                )
                .on_click(cx.listener(|home, _, _, cx| {
                    cx.stop_propagation();
                    home.toggle_menu(HomeMenu::Sort, None, cx);
                })),
            )
            .when(sort_open, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(m.control + t.space.xs))
                        .right_0()
                        .child(self.sort_menu_popup(kit, cx)),
                )
            });

        let status = self
            .controller
            .opening()
            .map(|name| format!("Opening “{name}”…"))
            .or_else(|| self.notice.clone());

        div()
            .id("home-header")
            .debug_selector(|| "home-header".into())
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(t.space.md))
            .px(px(t.space.xxl))
            .pt(px(t.space.xl))
            .pb(px(t.space.md))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .child(
                        div()
                            .id("home-title")
                            .debug_selector(|| "home-title".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_role(t, Text::Headline)
                            .text_color(rgb(c.text))
                            .child(section_title(section)),
                    )
                    .child(search)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(t.space.md))
                            .child(
                                kit.button("home-open-file", "Open…", Button::Neutral, None, None)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|home, _, _, cx| {
                                        home.open_menu = None;
                                        home.pick_project_file(cx);
                                    })),
                            )
                            .child(
                                kit.button(
                                    "home-import",
                                    "Import Media…",
                                    Button::Neutral,
                                    None,
                                    None,
                                )
                                .cursor_pointer()
                                .on_click(cx.listener(|home, _, _, cx| {
                                    home.open_menu = None;
                                    home.owner.import_media(cx);
                                })),
                            )
                            .child(
                                kit.button(
                                    "home-new-project",
                                    "New Project",
                                    Button::Primary,
                                    Some("plus"),
                                    None,
                                )
                                .cursor_pointer()
                                .on_click(cx.listener(|home, _, _, cx| {
                                    home.open_menu = None;
                                    home.begin_new_project(cx);
                                })),
                            ),
                    ),
            )
            .child(
                div()
                    .h(px(m.control))
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .child(
                        div()
                            .flex_none()
                            .text_role(t, Text::Body)
                            .font_features(kit::tabular())
                            .text_color(rgb(c.muted))
                            .child(format!(
                                "{count} {}",
                                if count == 1 { "project" } else { "projects" }
                            )),
                    )
                    .children(status.map(|text| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_role(t, Text::Body)
                            .text_color(rgb(c.secondary))
                            .child(text)
                    }))
                    .child(div().flex_1())
                    .when(
                        section == Section::Deleted && self.controller.trash_count() > 0,
                        |bar| {
                            bar.child(
                                kit.button(
                                    "home-empty-trash",
                                    "Empty Trash…",
                                    Button::Quiet,
                                    Some("trash"),
                                    None,
                                )
                                .cursor_pointer()
                                .on_click(cx.listener(|home, _, _, cx| {
                                    home.open_menu = None;
                                    let _ = home.controller.empty_trash();
                                    home.pump(cx);
                                })),
                            )
                        },
                    )
                    .child(sort_btn)
                    .child(self.view_switch(kit, cx)),
            )
            .into_any_element()
    }

    fn empty_state(
        &self,
        content: Content,
        kit: &Kit,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let inner = match content {
            Content::Loading => kit
                .empty_state("folder", "Loading Projects", "Reading your project library…")
                .into_any_element(),
            Content::Unavailable { message, action } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(t.space.xl))
                .child(kit.empty_state("exclamationmark.triangle.fill", message, ""))
                .child(
                    kit.button("home-retry", action, Button::Neutral, None, None)
                        .cursor_pointer()
                        .on_click(cx.listener(|home, _, _, cx| {
                            let _ = home.controller.refresh();
                            home.pump(cx);
                        })),
                )
                .into_any_element(),
            Content::Empty(state) => {
                let button = if !self.controller.query.text.trim().is_empty() {
                    Some(
                        kit.button("home-clear-search", "Clear Search", Button::Neutral, None, None)
                            .cursor_pointer()
                            .on_click(cx.listener(|home, _, _, cx| {
                                home.clear_search_input(cx);
                            }))
                            .into_any_element(),
                    )
                } else {
                    state.action.map(|action| {
                        kit.button(
                            "home-empty-create",
                            action,
                            Button::Neutral,
                            Some("plus"),
                            None,
                        )
                        .cursor_pointer()
                        .on_click(cx.listener(|home, _, _, cx| {
                            home.begin_new_project(cx);
                        }))
                        .into_any_element()
                    })
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(t.space.xl))
                    .child(kit.empty_state(state.symbol, state.title, &state.detail))
                    .children(button)
                    .into_any_element()
            }
            Content::Projects => div().into_any_element(),
        };
        div()
            .id("home-empty-state")
            .debug_selector(|| "home-empty-state".into())
            .size_full()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(t.space.xxl))
            .pb(px(t.metrics.toolbar))
            .child(inner)
            .into_any_element()
    }

    fn grid(
        &self,
        rows: Vec<Row>,
        sheet_width: f32,
        kit: &Kit,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let c = &t.colors;
        let content_state = if self.library_waiting {
            Content::Loading
        } else {
            self.controller.content()
        };
        if rows.is_empty() {
            return self.empty_state(content_state, kit, cx);
        }
        match self.layout {
            Layout::Grid => {
                let gap = t.space.xl;
                let inner_w = (sheet_width - 2. * t.space.xxl).max(0.);
                let card_width = if inner_w > 0. {
                    let fit = |least: f32| ((inner_w + gap) / (least + gap)).floor() as usize;
                    let cols = if fit(CARD_WIDTH) >= 4 {
                        fit(CARD_WIDTH)
                    } else {
                        fit(CARD_MIN_WIDTH).clamp(1, 3)
                    };
                    ((inner_w - gap * (cols - 1) as f32) / cols as f32)
                        .floor()
                        .max(CARD_MIN_WIDTH)
                } else {
                    CARD_WIDTH
                };
                let children: Vec<AnyElement> = rows
                    .into_iter()
                    .map(|row| self.card(row, card_width, kit, now, cx))
                    .collect();
                div()
                    .id("home-project-grid")
                    .debug_selector(|| "home-project-grid".into())
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap(px(gap))
                    .px(px(t.space.xxl))
                    .pt(px(t.space.md))
                    .pb(px(t.space.xxl))
                    .children(children)
                    .into_any_element()
            }
            Layout::List => {
                let col_header = div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.lg))
                    .h(px(t.metrics.row))
                    .px(px(t.space.md))
                    .text_role(t, Text::Caption)
                    .text_color(rgb(c.muted))
                    .child(div().flex_none().w(px(((t.metrics.form_row - t.space.lg) * 16. / 9.).round())))
                    .child(div().flex_1().min_w_0().child("Name"))
                    .child(div().flex_none().w(px(140.)).child(if self.controller.query.section == Section::Deleted {
                        "Deleted"
                    } else {
                        "Edited"
                    }))
                    .child(div().flex_none().w(px(72.)).child("Duration"))
                    .child(div().flex_none().w(px(100.)).child("Size"))
                    .child(div().flex_none().w(px(t.metrics.control)));
                let children: Vec<AnyElement> = rows
                    .into_iter()
                    .map(|row| self.list_row(row, kit, now, cx))
                    .collect();
                div()
                    .id("home-project-grid")
                    .debug_selector(|| "home-project-grid".into())
                    .flex()
                    .flex_col()
                    .px(px(t.space.xxl))
                    .pt(px(t.space.xs))
                    .pb(px(t.space.xxl))
                    .child(col_header)
                    .child(kit.separator().mb(px(t.space.xs)))
                    .children(children)
                    .into_any_element()
            }
        }
    }

    fn content(
        &self,
        rows: Vec<Row>,
        sheet_width: f32,
        kit: &Kit,
        now: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &kit.t;
        let (c, m) = (&t.colors, &t.metrics);
        let count = rows.len();
        let empty = rows.is_empty();
        div()
            .id("home-content")
            .relative()
            .flex_1()
            .min_w_0()
            .my(px(m.dock_gap))
            .mr(px(m.dock_gap))
            .flex()
            .flex_col()
            .corner(t, m.panel_radius)
            .bg(rgb(c.panel))
            .elevated(t, Elevation::Panel)
            .overflow_hidden()
            .child(self.header(count, sheet_width, kit, window, cx))
            .child(if empty {
                div()
                    .id("home-scroll")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.grid(rows, sheet_width, kit, now, cx))
            } else {
                div()
                    .id("home-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.grid(rows, sheet_width, kit, now, cx))
            })
            .children(self.delete_toast.clone())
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.activate_library(cx);
        self.poll_and_pump(cx);
        self.motion.frame(window);
        let tokens = pm_shell::scale().clone();
        let c = &tokens.colors;
        let kit = Kit::new(&tokens, &self.motion, Self::motion, window, cx);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as i64);
        let rows = self.controller.rows.clone();
        self.load_next_poster(&rows, cx);
        let sheet_width =
            (f32::from(window.viewport_size().width) - tokens.metrics.sidebar - tokens.metrics.dock_gap)
                .max(0.);
        let sidebar = self.sidebar(&kit, cx);
        let content = self.content(rows, sheet_width, &kit, now, window, cx);
        div()
            .id("linux-home")
            .track_focus(&self.focus)
            .focusable()
            .size_full()
            .flex()
            .bg(rgb(c.window))
            .text_color(rgb(c.text))
            .capture_any_mouse_down(cx.listener(|home, _, _, _| {
                home.dismissed_menu = None;
                home.suppress_menu_click = None;
            }))
            .text_role(&tokens, Text::Body)
            .font_family(pm_design::TEXT_FONT)
            .on_key_down(cx.listener(|home, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if key == "f" && event.keystroke.modifiers.secondary() {
                    cx.stop_propagation();
                    home.search.update(cx, |input, cx| input.focus_input(window, cx));
                } else if key == "escape" {
                    if home.open_menu.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                    } else if !home.controller.query.text.is_empty() {
                        cx.stop_propagation();
                        home.clear_search_input(cx);
                    }
                } else if key == "enter" && !home.search.read(cx).is_editing_in(window) {
                    if let Some(id) = home.controller.selected.clone() {
                        cx.stop_propagation();
                        let _ = home.controller.double_click(&id, event.keystroke.modifiers.alt);
                        home.pump(cx);
                    }
                } else if !home.search.read(cx).is_editing_in(window) {
                    match key {
                        "left" | "up" => {
                            cx.stop_propagation();
                            home.controller.move_selection(-1);
                            cx.notify();
                        }
                        "right" | "down" => {
                            cx.stop_propagation();
                            home.controller.move_selection(1);
                            cx.notify();
                        }
                        _ => {}
                    }
                }
            }))
            .child(sidebar)
            .child(content)
            .child(kit.settle())
    }
}

struct LocalDateTime {
    year: i32,
    month: usize,
    day: i32,
    hour: i32,
    minute: i32,
}

fn local_parts(ms: i64) -> Option<LocalDateTime> {
    let secs = ms.div_euclid(1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&secs, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some(LocalDateTime {
        year: tm.tm_year + 1900,
        month: tm.tm_mon.clamp(0, 11) as usize,
        day: tm.tm_mday,
        hour: tm.tm_hour,
        minute: tm.tm_min,
    })
}

fn format_local_time(at_ms: Option<i64>, now_ms: i64, exact_for_repeated: bool) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some(at) = at_ms else {
        return ago(at_ms, now_ms);
    };
    let (Some(at_p), Some(now_p)) = (local_parts(at), local_parts(now_ms)) else {
        return ago(at_ms, now_ms);
    };
    let diff_secs = (now_ms - at) / 1000;
    if (0..3600).contains(&diff_secs) {
        if diff_secs < 90 {
            if exact_for_repeated {
                return format!("today, {:02}:{:02}", at_p.hour, at_p.minute);
            }
            return "just now".into();
        }
        return format!("{} min ago", (diff_secs as f64 / 60.).round() as i64);
    }
    if (at_p.year, at_p.month, at_p.day) == (now_p.year, now_p.month, now_p.day) {
        return format!("today, {:02}:{:02}", at_p.hour, at_p.minute);
    }
    let mon = MONTHS[at_p.month];
    if at_p.year == now_p.year {
        if exact_for_repeated {
            format!("{} {mon}, {:02}:{:02}", at_p.day, at_p.hour, at_p.minute)
        } else {
            format!("{} {mon}", at_p.day)
        }
    } else if exact_for_repeated {
        format!(
            "{} {mon} {}, {:02}:{:02}",
            at_p.day, at_p.year, at_p.hour, at_p.minute
        )
    } else {
        format!("{} {mon} {}", at_p.day, at_p.year)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surfaces::library::controller::Command;
    use crate::surfaces::library::model::Snapshot;
    use gpui::{TestAppContext, VisualTestContext, size};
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

        fn import_media(&self, _cx: &mut App) {
            self.events.borrow_mut().push("import-media".into());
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
                let png = crate::comment_attach::encode_png(1, 1, &[255, 0, 0, 255]).unwrap();
                let image = Arc::new(Image::from_bytes(ImageFormat::Png, png));
                home.posters.insert("p1".into(), (None, Some(image)));
                home.pump(cx);
            });
        });
        repaint(&mut vcx);

        let sidebar = vcx.debug_bounds("home-sidebar").expect("sidebar painted");
        let header = vcx.debug_bounds("home-header").expect("header painted");
        let search = vcx.debug_bounds("home-search").expect("search painted");
        let grid = vcx.debug_bounds("home-project-grid").expect("grid painted");
        let card = vcx.debug_bounds("home-card-p1").expect("card painted");
        let poster = vcx.debug_bounds("home-poster-p1").expect("poster painted");
        assert!(f32::from(poster.size.width) > 0.);
        assert!(f32::from(poster.size.width) < f32::from(card.size.width));
        assert!((f32::from(sidebar.size.width) - pm_shell::scale().metrics.sidebar).abs() < 1.);
        assert!(f32::from(search.size.width) >= 319.);
        assert!(
            f32::from(header.origin.x) >= f32::from(sidebar.origin.x + sidebar.size.width) - 1.
        );
        assert!(f32::from(card.origin.x) >= f32::from(grid.origin.x));
        assert!(f32::from(card.size.width) >= 235.);
    }
}
