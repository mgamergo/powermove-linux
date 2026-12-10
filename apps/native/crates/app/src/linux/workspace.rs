//! Shared dock workspace on the GPUI Linux window host.
use super::{Editor, Published, audio};
use crate::platform::PlatformIo;
use gpui::{AnyElement, App, AppContext, Entity, IntoElement, Window, WindowOptions};
use pm_kernel::{KernelHandle, session::SessionSource};
use pm_shell::{Command, integration::Integration, layout::Rect};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

pub(super) fn open(
    options: WindowOptions,
    kernel: KernelHandle,
    profile: PathBuf,
    fonts: pm_render::text::host::RenderFonts,
    audio: audio::Audio,
    mcp: Arc<crate::mcp::Host>,
    source: Option<SessionSource>,
    cx: &mut App,
) -> anyhow::Result<(gpui::WindowHandle<pm_shell::view::Editor>, Entity<Editor>)> {
    let controller = Rc::new(RefCell::new(None));
    let installed = controller.clone();
    let window = pm_shell::linux::open_integrated(
        options,
        move |host, window, cx| {
            let key = window.window_handle().window_id().as_u64();
            let changes = mcp.attach_window(key);
            let editor = cx.new(|cx| {
                let mut editor = Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx);
                editor.set_window_key(key);
                editor.panels.host = Some(host);
                editor.install_mcp(mcp.clone(), key, changes, window, cx);
                editor.attach(source, cx);
                editor
            });
            *installed.borrow_mut() = Some(editor.clone());
            let owner: Rc<dyn super::home::HomeOwner> =
                Rc::new(super::home::EditorHomeOwner::new(editor.downgrade(), key));
            let home = cx.new(|cx| super::home::LinuxHome::new(kernel, profile, owner, cx));
            editor.update(cx, |editor, _| {
                editor.home = Some(home.downgrade());
            });
            Rc::new(Bridge(editor, home))
        },
        cx,
    )?;
    Ok((
        window,
        controller.borrow_mut().take().expect("the editor opened"),
    ))
}

fn workspace_json(v: &pm_model::Value) -> serde_json::Value {
    serde_json::from_str(&pm_model::json::to_canonical_string(v)).unwrap_or_default()
}
fn workspace_model(v: &serde_json::Value) -> Option<pm_model::Value> {
    pm_model::json::parse(&v.to_string()).ok()
}

/// The hosted workspace's one status line. A transient editor message says
/// what just happened; behind it a persistent preview error or the extension
/// degradation notice is the state that does not clear itself.
pub(super) fn status_line(
    status: &str,
    preview_error: Option<&str>,
    extension_notice: Option<&str>,
) -> String {
    if !status.is_empty() {
        return status.to_owned();
    }
    if let Some(error) = preview_error {
        return error.to_owned();
    }
    if let Some(notice) = extension_notice {
        return notice.to_owned();
    }
    String::new()
}

impl Editor {
    /// The shell's workspace store is the kernel's, exactly as on macOS:
    /// named workspaces and defaults are kernel settings, while the active
    /// project's arrangement travels in its document (`ws`).
    pub(super) fn workspace_store(&self) -> Rc<pm_shell::workspace::Store> {
        let state = self.kernel.state();
        let project = self.published.as_ref().map(|p| p.workspace.clone());
        let mut cache = self.workspace_store.borrow_mut();
        if let Some((revision, seen, store)) = &*cache
            && *revision == state.revision
            && *seen == project
        {
            return store.clone();
        }
        let setting = |key: &str| {
            state
                .settings
                .get(key)
                .and_then(pm_model::Value::as_str)
                .map(str::to_owned)
        };
        let stored = state
            .settings
            .get("workspaces")
            .map(workspace_json)
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let trashed = state
            .settings
            .get("workspaceTrash")
            .map(workspace_json)
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|w| w["id"].as_str().map(str::to_owned))
            .collect();
        let store = Rc::new(pm_shell::workspace::Store {
            trashed,
            records: pm_shell::workspace::seeded(&stored),
            current: setting("workspace"),
            default: setting("defaultWorkspace"),
            project: project.as_ref().map(workspace_json),
            project_id: self.session.as_ref().map(|s| s.project.clone()),
        });
        *cache = Some((state.revision, project, store.clone()));
        store
    }

    pub(super) fn write_workspace(&self, write: pm_shell::workspace::Write) {
        use pm_kernel::{
            WorkspaceCall,
            state::{StateOp, StateTransaction},
        };
        use pm_shell::workspace::Write;
        let ops = match write {
            Write::Active { before, after } => {
                let (Some(expected), Some(next)) =
                    (workspace_model(&before), workspace_model(&after))
                else {
                    return;
                };
                if let Some(session) = &self.session {
                    drop(self.kernel.call(
                        &session.project,
                        pm_kernel::Request::new(
                            pm_kernel::Caller::native(),
                            WorkspaceCall::Replace { expected, next },
                        ),
                    ));
                    return;
                }
                let id = after["id"].as_str().map(pm_model::Value::from);
                vec![
                    StateOp::Workspace {
                        record: next,
                        base: Some(expected),
                    },
                    StateOp::Setting {
                        key: "workspace".into(),
                        value: id,
                    },
                ]
            }
            Write::Upsert(record) => match workspace_model(&record) {
                Some(record) => vec![StateOp::Workspace { record, base: None }],
                None => return,
            },
            Write::Archive(id) => vec![StateOp::ArchiveWorkspace {
                id,
                deleted_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0., |d| d.as_millis() as f64),
            }],
            Write::Default(id) => vec![StateOp::Setting {
                key: "defaultWorkspace".into(),
                value: Some(id.as_str().into()),
            }],
        };
        drop(self.kernel.state_transaction(StateTransaction {
            expected_revision: None,
            ops,
        }));
    }
}

fn quit_command(command: &str) -> bool {
    matches!(command, "quit" | pm_shell::menu::QUIT_ACTION)
}

struct Bridge(Entity<Editor>, Entity<super::home::LinuxHome>);

impl Bridge {
    fn published<'a>(&self, cx: &'a App) -> Option<&'a Arc<Published>> {
        self.0.read(cx).published.as_ref()
    }
}

impl Integration for Bridge {
    fn observe(&self, cx: &mut gpui::Context<pm_shell::view::Editor>) {
        cx.observe(&self.0, |_, _, cx| cx.notify()).detach();
        let shell = cx.entity().downgrade();
        let _ = self.0.update(cx, |editor, _| {
            editor.shell = Some(shell);
        });
    }

    fn command(&self, command: &Command, window: &mut Window, cx: &mut App) -> bool {
        #[cfg(debug_assertions)]
        if let Some(trace) = cx.try_global::<super::acceptance::DispatchTrace>() {
            trace.commands.borrow_mut().push(command.clone());
        }
        self.0.update(cx, |editor, cx| {
            if command.name == "viewer.applyLut" {
                editor.apply_lut(cx);
                return true;
            }
            if matches!(
                command.name.as_str(),
                "color.importCdl"
                    | "color.exportCdl"
                    | "color.importCdlFile"
                    | "color.exportCdlFile"
            ) {
                let path = command
                    .args
                    .first()
                    .and_then(|value| value.as_str())
                    .map(std::path::PathBuf::from);
                if command.name.ends_with("File") && path.is_none() {
                    editor.message("Give the CDL file’s path.", cx);
                    return false;
                }
                if command.name.starts_with("color.import") {
                    editor.import_cdl(path, cx);
                } else {
                    editor.export_cdl(path, cx);
                }
                return true;
            }
            if let Some(refusal) = crate::seams::extensions::visible_refusal(&command.name) {
                editor.message(refusal, cx);
                return true;
            }
            if editor.scopes_command(&command.name, cx) {
                return true;
            }
            if editor.panel_menu_command(&command.name, cx)
                || editor.vector_command(&command.name, &command.args, cx)
                || editor.viewer_command(&command.name, &command.args, command.token.is_some(), cx)
                || editor.timeline_effect(&command.name, &command.args, cx)
                || editor.transport_command(
                    &command.name,
                    &command.args,
                    command.token.is_some(),
                    cx,
                )
            {
                return true;
            }
            if command.name.starts_with("shuttle") {
                // The shuttle is the transport's own: a declined press (a
                // keyboard shuttle while stopped) falls through the keymap,
                // never into the menu path, which starts from a stop.
                return false;
            }
            if quit_command(&command.name) && editor.finish_text_before_quit(window, cx) {
                return true;
            }
            match command.name.as_str() {
                "quit" | pm_shell::menu::QUIT_ACTION => {
                    cx.defer(super::routing::request_quit);
                    return true;
                }
                "closeWindow" => {
                    editor.request_close(super::CloseIntent::Window, window, cx);
                    return true;
                }
                "closeTab" => {
                    editor.request_close(super::CloseIntent::Project, window, cx);
                    return true;
                }
                "copyText" => {
                    if let Some(text) = command.args.first().and_then(|value| value.as_str()) {
                        crate::platform::linux::io(cx).write_clipboard_text(text);
                    }
                    return true;
                }
                "providerKey.openai" | "providerKey.anthropic" => {
                    let kind = if command.name == "providerKey.openai" {
                        super::key_prompt::Kind::OpenAi
                    } else {
                        super::key_prompt::Kind::Anthropic
                    };
                    let accounts = editor
                        .panels
                        .application
                        .as_ref()
                        .and_then(|mounted| mounted.runtime.agent_accounts());
                    if let Some(accounts) = accounts {
                        super::key_prompt::open(kind, accounts, window, cx);
                    }
                    return true;
                }
                "settings" if editor.panels.application.is_some() => {
                    editor.open_panel_window("settings", Some(window), cx);
                    return true;
                }
                "agent" if editor.panels.application.is_some() => {
                    editor.open_panel_window("agent", Some(window), cx);
                    return true;
                }
                "export" if editor.panels.project.is_some() && !editor.busy => {
                    editor.open_panel_window("export", Some(window), cx);
                    return true;
                }
                _ => {}
            }
            if let Some(id) = command.name.strip_prefix("takeRestore:") {
                editor.restore_take(id, cx);
                return true;
            }
            if let Some(id) = command.name.strip_prefix("takeDelete:") {
                editor.delete_take(id, cx);
                return true;
            }
            if crate::takes_panel::dispatch(&command.name, || editor.save_take(cx)) {
                return true;
            }
            if command.name == "shader.compile" || command.name.starts_with("shader.preset:") {
                use crate::shader_panel::ShaderPanelController;
                return editor.shader_command(&command.name, cx);
            }
            if command.name == "panelLibrary" {
                if let Some(host) = &editor.panels.host {
                    host.borrow()
                        .send_command("panel:activate:panel-library", vec![]);
                }
                return true;
            }
            if command.name == "mixerToggleMute" {
                if let Some(id) = editor.selected_layer() {
                    editor.mixer_toggle_mute(&id, cx);
                }
                return true;
            }
            if let Some(id) = command.name.strip_prefix("mixerMute:") {
                editor.mixer_toggle_mute(id, cx);
                return true;
            }
            if command.name == "mixerToggleSolo" {
                if let Some(id) = editor.selected_layer() {
                    editor.mixer_toggle_solo(&id, cx);
                }
                return true;
            }
            if let Some(id) = command.name.strip_prefix("mixerSolo:") {
                editor.mixer_toggle_solo(id, cx);
                return true;
            }
            if command.name == "mixerResetLevel" {
                if let Some(id) = editor.selected_layer() {
                    editor.mixer_reset_level(Some(&id), cx);
                }
                return true;
            }
            if command.name == "mixerResetMasterLevel" {
                editor.mixer_reset_level(None, cx);
                return true;
            }
            if let Some(id) = command.name.strip_prefix("mixerResetLevel:") {
                editor.mixer_reset_level(Some(id), cx);
                return true;
            }
            if editor.command_available(&command.name, cx) {
                editor.edit_command(&command.name, &command.args, window, cx);
                true
            } else {
                false
            }
        })
    }

    fn key_up(&self, key: &str, cx: &mut App) {
        let _ = self.0.update(cx, |editor, cx| {
            editor.nudge_key_up(key, cx);
            editor.shuttle_key_up(key, cx);
        });
    }

    fn shortcut_key(&self, event: &gpui::KeyDownEvent, cx: &mut App) -> bool {
        self.0
            .update(cx, |editor, cx| editor.capture_shortcut_key(event, cx))
    }

    fn cancel_gesture(&self, cx: &mut App) -> bool {
        if self
            .0
            .update(cx, |editor, cx| editor.mixer_cancel_gesture(cx))
        {
            return true;
        }
        let views = self.0.read(cx).panels.grade_views();
        views
            .into_iter()
            .any(|view| view.update(cx, |view, cx| view.cancel_grade(cx)))
    }

    fn window_inactive(&self, cx: &mut App) {
        let _ = self.0.update(cx, |editor, cx| editor.nudge_focus_lost(cx));
    }

    fn checked(&self, cx: &App) -> std::collections::BTreeSet<String> {
        self.0.read(cx).checked_commands(cx)
    }

    fn transition_refusal(&self, cx: &App) -> Option<String> {
        self.0.read(cx).transition_refusal().map(str::to_owned)
    }

    fn disabled(&self, cx: &App) -> std::collections::BTreeSet<String> {
        let editor = self.0.read(cx);
        pm_shell::menu::menus()
            .into_iter()
            .flat_map(|(_, entries)| entries)
            .filter(|item| !item.command.is_empty())
            .map(|item| item.command)
            .filter(|name| {
                !matches!(
                    name.as_str(),
                    "quit"
                        | pm_shell::menu::QUIT_ACTION
                        | "closeTab"
                        | "closeWindow"
                        | "palette"
                        | "toggleSidebar"
                        | "toggleInspector"
                        | "maximizePanel"
                        | "restorePanel"
                        | "panels"
                        | "workspaces"
                        | "panelLibrary"
                ) && !(matches!(name.as_str(), "settings" | "agent")
                    && editor.panels.application.is_some())
                    && !editor.command_available(name, cx)
            })
            .collect()
    }

    fn panel(
        &self,
        id: &str,
        bounds: Rect,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if id == "viewer" {
            self.0
                .update(cx, |editor, cx| editor.sync_preview_device(window, cx));
        }
        if let Some(panel) = self.0.read(cx).panel_view(id) {
            return Some(panel.into_any_element());
        }
        self.0.update(cx, |editor, cx| match id {
            "viewer" => editor
                .viewer
                .canvas
                .clone()
                .map(|canvas| canvas.into_any_element()),
            "inspector" => Some(editor.inspector_view(true, cx).into_any_element()),
            "captions" => Some(editor.captions_panel_element(window, cx)),
            "notes" => editor.notes_panel(id, bounds, window, cx),
            "perf" => editor.perf_panel(id, cx),
            "takes" => editor.takes_panel(id, bounds, cx),
            "mixer" => editor.mixer_panel(id, bounds, cx),
            "shader" => editor.shader_panel(id, bounds, window, cx),
            "scopes" => editor.scopes_panel(id, cx),
            "panel-library" => editor.panel_library_panel(id, bounds, window, cx),
            "timeline" => editor
                .timeline_surface
                .clone()
                .map(|timeline| super::timeline::view(timeline, editor.time).into_any_element()),
            _ => None,
        })
    }

    fn header(
        &self,
        id: &str,
        _: Rect,
        tabbed: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if id == "scopes" {
            return Some(self.0.update(cx, |editor, cx| editor.scopes_header(cx)));
        }
        let panel = self.0.read(cx).panel_view(id)?;
        panel.update(cx, |view, cx| view.header(tabbed, window, cx))
    }

    fn home(&self, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let visible = self.published(cx).is_none();
        self.1.update(cx, |home, cx| home.set_visible(visible, cx));
        if !visible {
            return None;
        }
        Some(self.1.clone().into_any_element())
    }

    fn modal(&self, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let editor = self.0.read(cx);
        let owner = editor.window_ref();
        editor.sheet_host.modal_element_for(&owner)
    }

    fn modal_active(&self, cx: &App) -> bool {
        let editor = self.0.read(cx);
        let owner = editor.window_ref();
        editor.sheet_host.has_active_modal_for(&owner)
    }

    fn action_toast(&self, cx: &mut App) -> Option<AnyElement> {
        self.0
            .read(cx)
            .action_toast
            .clone()
            .map(|toast| toast.into_any_element())
    }

    fn workspace_overlay(&self, cx: &mut App) -> Option<AnyElement> {
        self.0
            .update(cx, |editor, cx| editor.project_preview_element(cx))
    }

    fn recent(&self, cx: &App) -> Vec<(String, String)> {
        super::routing::shared_recents(cx).unwrap_or_else(|| self.0.read(cx).recent.clone())
    }

    fn workspaces(&self, cx: &App) -> Option<Rc<pm_shell::workspace::Store>> {
        Some(self.0.read(cx).workspace_store())
    }

    fn contributed_panels(&self, _cx: &App) -> Vec<(String, String)> {
        vec![("panel-library".into(), "Panel Library".into())]
    }

    fn remembered_panel_titles(&self, cx: &App) -> Vec<(String, String)> {
        crate::panel_titles::remembered_titles(&self.0.read(cx).profile)
    }

    fn write_workspace(&self, write: pm_shell::workspace::Write, cx: &mut App) {
        self.0.read(cx).write_workspace(write);
    }

    fn open_panels(&self, open: &[&str], cx: &mut App) {
        self.0
            .update(cx, |editor, cx| editor.sync_panel_parking(open, cx));
    }

    fn panel_closed(&self, id: &str, cx: &mut App) {
        if id == "scopes" {
            self.0.update(cx, |editor, _| {
                crate::scopes_panel::hide_scopes(editor);
            });
        }
    }

    fn shown_panels(&self, shown: &[&str], cx: &mut App) {
        if !shown.contains(&"scopes") {
            self.0.update(cx, |editor, _| {
                crate::scopes_panel::hide_scopes(editor);
            });
        }
    }

    fn project_id(&self, cx: &App) -> Option<String> {
        self.published(cx).map(|p| p.project.clone())
    }

    fn status(&self, cx: &App) -> String {
        let editor = self.0.read(cx);
        status_line(
            &editor.status,
            editor.preview_error.as_deref(),
            editor.extension_preview_notice.as_deref(),
        )
    }

    fn drop_paths(&self, paths: Vec<PathBuf>, cx: &mut App) {
        self.0.update(cx, |editor, cx| editor.drop_files(paths, cx));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_status_line_prefers_transient_then_error_then_extension_notice() {
        use super::status_line;
        assert_eq!(
            status_line("Copied", Some("error"), Some("notice")),
            "Copied"
        );
        assert_eq!(status_line("", Some("error"), Some("notice")), "error");
        assert_eq!(status_line("", None, Some("notice")), "notice");
        assert_eq!(status_line("", None, None), "");
    }

    use super::{Bridge, quit_command};
    use gpui::{AppContext as _, EmptyView, Entity, IntoElement as _, TestAppContext};
    use pm_kernel::KernelActor;
    use pm_shell::{integration::Integration, layout::Rect};
    use std::rc::Rc;

    #[test]
    fn quit_commands_are_both_routed() {
        assert!(quit_command("quit"));
        assert!(quit_command(pm_shell::menu::QUIT_ACTION));
        assert!(!quit_command("closeWindow"));
    }

    fn bridge_fixture(cx: &mut TestAppContext) -> (Bridge, KernelActor, tempfile::TempDir) {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = super::audio::Audio::new().unwrap();
        let editor = cx
            .new(|cx| super::super::Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx));
        let owner: Rc<dyn super::super::home::HomeOwner> = Rc::new(
            super::super::home::EditorHomeOwner::new(editor.downgrade(), 0),
        );
        let (port, _library_requests) =
            crate::surfaces::library::kernel::KernelLibraryPort::queued();
        let home =
            cx.new(|cx| super::super::home::LinuxHome::new_with_port(port, profile, owner, cx));
        (Bridge(editor, home), actor, temporary)
    }

    struct NativePanelRoot {
        editor: Entity<super::super::Editor>,
        welcome: Entity<super::super::home::LinuxHome>,
        mounted: Rc<std::cell::Cell<bool>>,
        id: &'static str,
    }

    impl gpui::Render for NativePanelRoot {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let bridge = Bridge(self.editor.clone(), self.welcome.clone());
            let bounds = Rect {
                x: 0.,
                y: 0.,
                w: 320.,
                h: 240.,
            };
            if let Some(panel) = bridge.panel(self.id, bounds, window, cx) {
                self.mounted.set(true);
                panel
            } else {
                gpui::div().into_any_element()
            }
        }
    }

    #[gpui::test]
    fn the_notes_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "notes",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(mounted.get(), "the workspace panel factory mounted Notes");
        actor.shutdown();
    }

    #[gpui::test]
    fn the_perf_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "perf",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(
            mounted.get(),
            "the workspace panel factory mounted Performance"
        );
        actor.shutdown();
    }

    #[gpui::test]
    fn the_takes_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "takes",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(mounted.get(), "the workspace panel factory mounted Takes");
        actor.shutdown();
    }

    #[gpui::test]
    fn the_mixer_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "mixer",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(mounted.get(), "the workspace panel factory mounted Mixer");
        actor.shutdown();
    }

    #[gpui::test]
    fn the_shader_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "shader",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(
            mounted.get(),
            "the workspace panel factory mounted Shader Lab"
        );
        actor.shutdown();
    }

    #[gpui::test]
    fn shader_commands_dispatch_through_the_workspace_bridge(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        for command in ["shader.compile", "shader.preset:0"] {
            let accepted = window
                .update(cx, |_, window, cx| {
                    bridge.command(
                        &pm_shell::Command {
                            name: command.into(),
                            args: vec![],
                            token: None,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            assert!(accepted, "{command} is routed");
        }
        actor.shutdown();
    }

    #[gpui::test]
    fn the_scopes_panel_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "scopes",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(mounted.get(), "the workspace panel factory mounted Scopes");
        actor.shutdown();
    }

    #[gpui::test]
    fn activating_scopes_through_the_shell_mounts_the_native_panel(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let kernel = actor.handle();
        kernel
            .open(
                "scopes-workspace-test",
                pm_kernel::OpenSource::Untitled(super::super::project::new_project()),
            )
            .wait()
            .unwrap()
            .unwrap();
        let published = kernel.published("scopes-workspace-test").unwrap();
        bridge
            .0
            .update(cx, |editor, _| editor.published = Some(published));
        let editor = bridge.0.clone();
        let integration: Rc<dyn Integration> = Rc::new(bridge);
        let (shell, _shell_cx) = cx.add_window_view(|_, cx| {
            let mut shell = pm_shell::view::Editor::new(
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                None,
                cx,
            );
            shell.integration = Some(integration);
            shell
        });
        let activated = shell.update(cx, |shell, cx| {
            shell.run_shell_command("panel:activate:scopes", cx)
        });
        assert!(activated, "panel:activate:scopes is a shell command");
        cx.run_until_parked();
        shell.update(cx, |shell, _| {
            assert!(
                shell.layout.find("scopes").is_some(),
                "activation put Scopes in the shared dock layout"
            );
        });
        let mounted = editor.read_with(cx, |editor, _| editor.scopes.view.is_some());
        assert!(
            mounted,
            "the activated panel mounted through the Linux integration"
        );
        actor.shutdown();
    }

    #[gpui::test]
    fn scope_commands_dispatch_through_the_workspace_bridge(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        for command in ["scopes.kind:1", "scopes.more:1"] {
            let accepted = window
                .update(cx, |_, window, cx| {
                    bridge.command(
                        &pm_shell::Command {
                            name: command.into(),
                            args: vec![],
                            token: None,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            assert!(accepted, "{command} is routed");
        }
        actor.shutdown();
    }

    #[gpui::test]
    fn the_panel_library_mounts_through_the_workspace_integration(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let mounted = Rc::new(std::cell::Cell::new(false));
        let root = NativePanelRoot {
            editor: bridge.0.clone(),
            welcome: bridge.1.clone(),
            mounted: mounted.clone(),
            id: "panel-library",
        };
        let _window = cx.add_window(move |_, _| root);
        cx.run_until_parked();
        assert!(
            mounted.get(),
            "the workspace panel factory mounted the Panel Library"
        );
        actor.shutdown();
    }

    #[gpui::test]
    fn the_panel_library_menu_command_dispatches_through_the_workspace_bridge(
        cx: &mut TestAppContext,
    ) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        let accepted = window
            .update(cx, |_, window, cx| {
                bridge.command(
                    &pm_shell::Command {
                        name: "panelLibrary".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted, "panelLibrary is routed");
        actor.shutdown();
    }

    #[gpui::test]
    fn the_panel_library_menu_item_is_enabled_for_an_open_project(cx: &mut TestAppContext) {
        let fixture = super::super::tests::opened_editor(cx);
        let owner: Rc<dyn super::super::home::HomeOwner> = Rc::new(
            super::super::home::EditorHomeOwner::new(fixture.editor.downgrade(), 0),
        );
        let (port, _library_requests) =
            crate::surfaces::library::kernel::KernelLibraryPort::queued();
        let profile = fixture.profile.clone();
        let welcome =
            cx.new(|cx| super::super::home::LinuxHome::new_with_port(port, profile, owner, cx));
        let bridge = Bridge(fixture.editor.clone(), welcome);
        assert!(
            pm_shell::menu::menus()
                .iter()
                .any(|(_, entries)| { entries.iter().any(|item| item.command == "panelLibrary") }),
            "the menu catalog carries Panel Library"
        );
        let disabled = cx.update(|cx| bridge.disabled(cx));
        assert!(
            !disabled.contains("panelLibrary"),
            "Panel Library stays enabled for an open project"
        );
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn the_save_take_menu_item_is_enabled_for_an_open_project(cx: &mut TestAppContext) {
        let fixture = super::super::tests::opened_editor(cx);
        let owner: Rc<dyn super::super::home::HomeOwner> = Rc::new(
            super::super::home::EditorHomeOwner::new(fixture.editor.downgrade(), 0),
        );
        let (port, _library_requests) =
            crate::surfaces::library::kernel::KernelLibraryPort::queued();
        let profile = fixture.profile.clone();
        let welcome =
            cx.new(|cx| super::super::home::LinuxHome::new_with_port(port, profile, owner, cx));
        let bridge = Bridge(fixture.editor.clone(), welcome);
        assert!(
            pm_shell::menu::menus().iter().any(|(_, entries)| {
                entries.iter().any(|item| item.command == "native.saveTake")
            })
        );
        let disabled = cx.update(|cx| bridge.disabled(cx));
        assert!(!disabled.contains("native.saveTake"));
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn take_commands_dispatch_through_the_workspace_bridge(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        for command in ["native.saveTake", "takeRestore:take-1", "takeDelete:take-1"] {
            let accepted = window
                .update(cx, |_, window, cx| {
                    bridge.command(
                        &pm_shell::Command {
                            name: command.into(),
                            args: vec![],
                            token: None,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            assert!(accepted, "{command} is routed");
        }
        actor.shutdown();
    }

    #[gpui::test]
    fn mixer_commands_dispatch_through_the_workspace_bridge(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        for command in [
            "mixerMute:layer-1",
            "mixerSolo:layer-1",
            "mixerResetLevel:layer-1",
            "mixerResetMasterLevel",
            "mixerToggleMute",
            "mixerToggleSolo",
            "mixerResetLevel",
        ] {
            let accepted = window
                .update(cx, |_, window, cx| {
                    bridge.command(
                        &pm_shell::Command {
                            name: command.into(),
                            args: vec![],
                            token: None,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap();
            assert!(accepted, "{command} is routed");
        }
        actor.shutdown();
    }

    #[gpui::test]
    fn extension_commands_refuse_visibly(cx: &mut TestAppContext) {
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        let accepted = window
            .update(cx, |_, window, cx| {
                bridge.command(
                    &pm_shell::Command {
                        name: "extension.v4:toy:run".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        let status = cx.update(|cx| bridge.status(cx));
        assert_eq!(status, crate::seams::extensions::LINUX_UNAVAILABLE);
        actor.shutdown();
    }

    #[gpui::test]
    fn close_and_quit_commands_dispatch_through_the_workspace_bridge(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (bridge, actor, _temporary) = bridge_fixture(cx);
        let window = cx.add_window(|_, _| EmptyView);
        let close = window
            .update(cx, |_, window, cx| {
                bridge.command(
                    &pm_shell::Command {
                        name: "closeWindow".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(close, "closeWindow is a workspace close command");
        cx.run_until_parked();
        assert!(
            window.update(cx, |_, _, _| ()).is_err(),
            "a sessionless editor close removes its window"
        );

        let quit_window = cx.add_window(|_, _| EmptyView);
        let quit = quit_window
            .update(cx, |_, window, cx| {
                bridge.command(
                    &pm_shell::Command {
                        name: "quit".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(quit, "quit is a workspace quit command");
        actor.shutdown();
    }
}
