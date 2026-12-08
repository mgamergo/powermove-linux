//! Shared dock workspace on the GPUI Linux window host.
use super::{Editor, Published, audio};
use crate::platform::PlatformIo;
use gpui::{
    AnyElement, App, AppContext, Entity, IntoElement, ParentElement, Styled, Window, WindowOptions,
    div, px,
};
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
            let tokens = host.borrow().tokens().clone();
            let key = window.window_handle().window_id().as_u64();
            let changes = mcp.attach_window(key);
            let editor = cx.new(|cx| {
                let mut editor = Editor::new(kernel, profile, fonts, audio, cx);
                editor.set_window_key(key);
                editor.panels.host = Some(host);
                editor.install_mcp(mcp.clone(), key, changes, window, cx);
                editor.attach(source, cx);
                editor
            });
            *installed.borrow_mut() = Some(editor.clone());
            let owner = editor.downgrade();
            let welcome = cx.new(|cx| {
                use pm_shell::welcome::{Button, Frame};
                let actions = Rc::new(move |action: &str, cx: &mut App| {
                    let _ = owner.update(cx, |editor, cx| match action {
                        "new" => editor.show_new_project_for_owner(key, cx),
                        "open" => editor.pick(super::Pick::Project, cx),
                        _ => {}
                    });
                });
                let mut view = pm_shell::welcome_view::WelcomeView::new(
                    tokens,
                    Frame {
                        surface: "linux-welcome".into(),
                        title: "Welcome to Powermove".into(),
                        line: "Create a project or open an existing Powermove file.".into(),
                        buttons: vec![
                            Button::new("new", "New Project"),
                            Button::new("open", "Open Project…"),
                        ],
                        default: Some("new".into()),
                        centred: true,
                        preview: Some("welcome".into()),
                        ..Frame::default()
                    },
                    actions,
                    cx,
                );
                view.stage = true;
                view.ground = true;
                view
            });
            Rc::new(Bridge(editor, welcome))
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

struct Bridge(Entity<Editor>, Entity<pm_shell::welcome_view::WelcomeView>);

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
            if matches!(
                command.name.as_str(),
                "viewer.applyLut"
                    | "color.importCdl"
                    | "color.exportCdl"
                    | "color.importCdlFile"
                    | "color.exportCdlFile"
            ) {
                editor.message(
                    "LUT and CDL import/export are not available in the Linux workspace yet",
                    cx,
                );
                return true;
            }
            if let Some(refusal) = crate::seams::extensions::visible_refusal(&command.name) {
                editor.message(refusal, cx);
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

    fn cancel_gesture(&self, cx: &mut App) -> bool {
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
                ) && !(matches!(name.as_str(), "settings" | "agent")
                    && editor.panels.application.is_some())
                    && !editor.command_available(name, cx)
            })
            .collect()
    }

    fn panel(&self, id: &str, _: Rect, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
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
        let panel = self.0.read(cx).panel_view(id)?;
        panel.update(cx, |view, cx| view.header(tabbed, window, cx))
    }

    fn home(&self, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        if self.published(cx).is_some() {
            return None;
        }
        let size = pm_shell::scale().metrics;
        Some(
            div()
                .size_full()
                .flex()
                .justify_center()
                .items_center()
                .child(
                    div()
                        .w(px(size.welcome_width))
                        .h(px(size.welcome_height))
                        .max_w_full()
                        .max_h_full()
                        .overflow_hidden()
                        .child(self.1.clone()),
                )
                .into_any_element(),
        )
    }

    fn modal(&self, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.0.read(cx).sheet_host.modal_element()
    }

    fn modal_active(&self, cx: &App) -> bool {
        self.0.read(cx).sheet_host.has_active_modal()
    }

    fn recent(&self, cx: &App) -> Vec<(String, String)> {
        super::routing::shared_recents(cx).unwrap_or_else(|| self.0.read(cx).recent.clone())
    }

    fn workspaces(&self, cx: &App) -> Option<Rc<pm_shell::workspace::Store>> {
        Some(self.0.read(cx).workspace_store())
    }

    fn write_workspace(&self, write: pm_shell::workspace::Write, cx: &mut App) {
        self.0.read(cx).write_workspace(write);
    }

    fn open_panels(&self, open: &[&str], cx: &mut App) {
        self.0
            .update(cx, |editor, cx| editor.sync_panel_parking(open, cx));
    }

    fn project_id(&self, cx: &App) -> Option<String> {
        self.published(cx).map(|p| p.project.clone())
    }

    fn status(&self, cx: &App) -> String {
        let editor = self.0.read(cx);
        editor
            .preview_error
            .as_deref()
            .filter(|_| editor.status.is_empty())
            .unwrap_or(&editor.status)
            .to_owned()
    }

    fn drop_paths(&self, paths: Vec<PathBuf>, cx: &mut App) {
        self.0.update(cx, |editor, cx| editor.drop_files(paths, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::{Bridge, quit_command};
    use gpui::{AppContext as _, EmptyView, TestAppContext};
    use pm_kernel::KernelActor;
    use pm_shell::integration::Integration;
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
        let editor = cx.new(|cx| super::super::Editor::new(kernel, profile, fonts, audio, cx));
        let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let welcome = cx.new(|cx| {
            pm_shell::welcome_view::WelcomeView::new(
                tokens,
                pm_shell::welcome::Frame {
                    surface: "linux-test-welcome".into(),
                    title: "Welcome".into(),
                    ..pm_shell::welcome::Frame::default()
                },
                Rc::new(|_: &str, _: &mut gpui::App| {}),
                cx,
            )
        });
        (Bridge(editor, welcome), actor, temporary)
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
