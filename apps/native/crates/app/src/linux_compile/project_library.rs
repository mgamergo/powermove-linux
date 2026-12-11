//! Real Linux Home/project-library surface for the compile-shell controller.
//! The shared library controller and kernel worker are unchanged; this file
//! adapts their narrow host effects to `session::Controller` through the
//! Linux SheetHost, AlertHost and PlatformIo seams.
use crate::linux::alert::LinuxAlertHost;
use crate::linux::home::{HomeOwner, LinuxHome, PreparedOpen};
use crate::linux::sheet::LinuxSheetHost;
use crate::seams::alert::{AlertHost, AlertOutcome};
use crate::seams::sheet::{
    OpenSheetHandle, SheetBlueprint, SheetError, SheetHost, SheetId,
};
use crate::seams::window::WindowRef;
use gpui::{AnyElement, App, AppContext, Context, Entity, WeakEntity};
use pm_kernel::session::{ShellCall, ShellReply};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub use crate::project_library_shared::{current_format, default_format};

/// The controller-facing library type is the real Linux Home surface itself.
pub type ProjectLibrary = LinuxHome;

impl LinuxHome {
    /// Poster cache notifications belong to the render-cache closure (M4).
    /// Linux Home already draws the truthful poster-unavailable state.
    pub fn poster_written(&mut self, _project: &str, cx: &mut Context<Self>) {
        cx.notify();
    }
    pub fn poster_forgotten(&mut self, _project: &str, cx: &mut Context<Self>) {
        cx.notify();
    }
    pub fn clear_search(&mut self, cx: &mut Context<Self>) {
        let mut query = self.library_controller().query.clone();
        query.text.clear();
        let _ = self.library_controller_mut().set_query(query);
        self.pump(cx);
    }
}

/// Home's owner over the real controller. All asynchronous project mutation
/// remains in `KernelLibraryPort`; this adapter only adopts the prepared
/// kernel reply and presents the sheets/alerts the portable controller asks
/// for.
pub(crate) struct ControllerHomeOwner {
    controller: WeakEntity<crate::session::Controller>,
    window_key: u64,
    sheets: Rc<RefCell<LinuxSheetHost>>,
    alerts: Rc<RefCell<LinuxAlertHost>>,
}

impl ControllerHomeOwner {
    pub(crate) fn new(
        controller: WeakEntity<crate::session::Controller>,
        window_key: u64,
        sheets: Rc<RefCell<LinuxSheetHost>>,
        alerts: Rc<RefCell<LinuxAlertHost>>,
    ) -> Self {
        Self {
            controller,
            window_key,
            sheets,
            alerts,
        }
    }

    fn update<R>(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut crate::session::Controller, &mut Context<crate::session::Controller>) -> R,
    ) -> Option<R> {
        let controller = self.controller.upgrade()?;
        Some(controller.update(cx, f))
    }
}

impl HomeOwner for ControllerHomeOwner {
    fn window_key(&self) -> u64 {
        self.window_key
    }

    fn open_prepared(&self, open: PreparedOpen, cx: &mut App) {
        let _ = self.update(cx, |controller, cx| {
            controller.adopt_compile_prepared(open, cx);
        });
    }

    fn focus_project(&self, project: &str, cx: &mut App) {
        let found = crate::entry::editors(cx).into_iter().any(|editor| {
            let showing = editor.read(cx).session.as_ref().is_some_and(|s| s.project == project);
            if showing {
                editor.update(cx, |editor, cx| {
                    editor.host.borrow().activate_window(cx);
                    editor.home = false;
                    cx.notify();
                });
            }
            showing
        });
        if !found {
            self.message("The project window is no longer open".into(), cx);
        }
    }

    fn reveal(&self, path: &Path, cx: &mut App) {
        crate::project_actions::reveal(&crate::platform::linux::io(cx), path);
    }

    fn open_project_file(&self, path: PathBuf, cx: &mut App) {
        let path = crate::linux::project::absolute_file_path(&path);
        let _ = self.update(cx, |controller, cx| {
            if controller.session.is_none() && !controller.opening {
                let id = crate::session::stable_id(&path);
                controller.compile_open_in_window(id, pm_kernel::session::SessionSource::File(path), cx);
            } else {
                crate::entry::open_in_new_window(crate::entry::Pending::File(path), cx);
            }
        });
    }

    fn open_sheet(
        &self,
        blueprint: SheetBlueprint,
        first: Option<&str>,
        _cx: &mut App,
    ) -> Result<OpenSheetHandle, SheetError> {
        self.sheets.borrow_mut().open_blueprint(
            &WindowRef::new(self.window_key),
            blueprint,
            first,
        )
    }

    fn sheet_text(&self, sheet: SheetId, id: &str, _cx: &mut App) -> String {
        self.sheets.borrow().text(sheet, id)
    }

    fn sheet_popup(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<usize> {
        self.sheets.borrow().popup(sheet, id)
    }

    fn sheet_swatch(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<String> {
        self.sheets.borrow().swatch(sheet, id)
    }

    fn sheet_changed_colour(&self, sheet: SheetId, id: &str, _cx: &mut App) -> Option<String> {
        self.sheets.borrow().changed_colour(sheet, id)
    }

    fn sheet_set_text(&self, sheet: SheetId, id: &str, value: &str, _cx: &mut App) {
        self.sheets.borrow_mut().set_text(sheet, id, value);
    }

    fn sheet_select(&self, sheet: SheetId, id: &str, index: usize, _cx: &mut App) {
        self.sheets.borrow_mut().select(sheet, id, index);
    }

    fn sheet_enable(&self, sheet: SheetId, id: &str, enabled: bool, _cx: &mut App) {
        self.sheets.borrow_mut().enable(sheet, id, enabled);
    }

    fn sheet_close(&self, sheet: SheetId, _cx: &mut App) {
        self.sheets.borrow_mut().close(sheet);
    }

    fn sheets_notify(&self, cx: &mut App) {
        self.sheets.borrow().notify(cx);
    }

    fn refresh_other_homes(&self, cx: &mut App) {
        for editor in crate::entry::editors(cx) {
            if editor.entity_id() == self.controller.entity_id() {
                continue;
            }
            let library = editor.read(cx).library.clone();
            if let Some(library) = library {
                library.update(cx, |home, cx| home.refresh_if_visible(cx));
            }
        }
    }

    fn alert_bool(
        &self,
        alert: crate::seams::alert::Alert<bool>,
        cx: &mut App,
    ) -> Option<async_channel::Receiver<Option<AlertOutcome<bool>>>> {
        Some(
            self.alerts
                .borrow_mut()
                .show(&WindowRef::new(self.window_key), alert, cx)
                .answer,
        )
    }

    fn message(&self, message: String, cx: &mut App) {
        let _ = self.update(cx, |controller, cx| controller.note(message, cx));
    }

    fn modal_element(&self, owner: &WindowRef) -> Option<AnyElement> {
        self.sheets.borrow().modal_element_for(owner)
    }
}

/// Construct Home for one compile-shell controller window.
pub(crate) fn mount(
    controller: &Entity<crate::session::Controller>,
    window_key: u64,
    kernel: pm_kernel::KernelHandle,
    profile: PathBuf,
    sheets: Rc<RefCell<LinuxSheetHost>>,
    alerts: Rc<RefCell<LinuxAlertHost>>,
    cx: &mut Context<crate::session::Controller>,
) -> Entity<ProjectLibrary> {
    let owner = Rc::new(ControllerHomeOwner::new(
        controller.downgrade(),
        window_key,
        sheets,
        alerts,
    ));
    cx.new(|cx| LinuxHome::new(kernel, profile, owner, cx))
}
