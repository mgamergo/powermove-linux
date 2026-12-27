//! Linux controller-owned Settings presentation and panel chooser menus.
//!
//! Settings is a sheet in the compile shell rather than an AppKit window. The
//! shared Settings panel still owns every row; this host owns navigation,
//! its application-runtime facts, key recording state and menu answers.
use crate::seams::modal::{ModalHost, ModalPlacement};
use crate::session::Controller;
use gpui::{
    Context, Entity, KeyDownEvent, SharedString, WeakEntity, Window, div, prelude::*, px, rgb,
};
use pm_builtins::{Builtins, PlatformRequest, Publication};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::builtins::{CompilePanelMenu, PanelMenuAnswer};

fn panel_menu_rows(
    values: &[Value],
    token: &str,
    index: &mut usize,
) -> Vec<pm_shell::MenuEntry> {
    let mut rows = Vec::new();
    for row in values {
        let current = *index;
        *index += 1;
        if row.is_null() || row.get("separator") == Some(&Value::Bool(true)) {
            rows.push(pm_shell::MenuEntry::separator());
            continue;
        }
        let Some(label) = row["label"].as_str() else {
            continue;
        };
        if let Some(children) = row["children"].as_array() {
            rows.push(pm_shell::MenuEntry::submenu(
                label,
                panel_menu_rows(children, token, index),
            ));
            continue;
        }
        if row["header"] == true {
            rows.push(pm_shell::MenuEntry::header(label));
            continue;
        }
        let mut item = pm_shell::MenuEntry::item(
            label,
            format!("linux.panel.menu.{token}.{current}"),
        )
        .checked(row["checked"] == true);
        item.enabled = row["disabled"] != true;
        rows.push(item);
        if row["separatorAfter"] == true {
            rows.push(pm_shell::MenuEntry::separator());
        }
    }
    rows
}

fn agent_menu_rows(values: &[Value], token: &str) -> Vec<pm_shell::MenuEntry> {
    let mut rows = Vec::new();
    let mut last_category: Option<&str> = None;
    for (index, row) in values.iter().enumerate() {
        let Some(label) = row["label"].as_str() else {
            continue;
        };
        let category = row["category"].as_str();
        if category.is_some() && category != last_category {
            rows.push(pm_shell::MenuEntry::header(category.unwrap_or_default()));
        }
        last_category = category;
        let informational = row["informational"] == true || row["kind"] == "heading";
        let mut item = if informational {
            pm_shell::MenuEntry::header(label)
        } else {
            pm_shell::MenuEntry::item(label, format!("linux.panel.menu.{token}.{index}"))
                .checked(row["checked"] == true)
        };
        item.enabled = !informational
            && row["disabled"] != true
            && row["kind"] != "status"
            && row["value"].as_str().is_some_and(|value| !value.is_empty());
        rows.push(item);
        if row["separatorAfter"] == true {
            rows.push(pm_shell::MenuEntry::separator());
        }
    }
    rows
}

fn settings_navigation(
    sidebar: &Value,
    runtime: Arc<Builtins>,
    tokens: &pm_design::Tokens,
) -> gpui::AnyElement {
    let active = sidebar["active"].as_str();
    let inset = tokens.settings.sidebar_inset;
    div()
        .id("settings-sections")
        .debug_selector(|| "settings-sections".into())
        .role(gpui::Role::TabList)
        .w(px(tokens.settings.sidebar))
        .flex_none()
        .h_full()
        .overflow_y_scroll()
        .p(px(inset))
        .bg(rgb(tokens.colors.panel))
        .children(
            sidebar["sections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|section| {
                    let id = section["id"].as_str()?.to_owned();
                    let title = section["title"].as_str()?.to_owned();
                    let selected = active == Some(id.as_str());
                    let debug_id = id.clone();
                    let runtime = runtime.clone();
                    Some(
                        div()
                            .id(SharedString::from(id.clone()))
                            .debug_selector(move || debug_id.clone())
                            .role(gpui::Role::Tab)
                            .aria_selected(selected)
                            .h(px(tokens.settings.sidebar_row))
                            .px(px(tokens.space.sm))
                            .rounded(px(tokens.radius.sm))
                            .flex()
                            .items_center()
                            .text_size(px(tokens.typography.body))
                            .text_color(rgb(tokens.colors.text))
                            .when(selected, |row| row.bg(rgb(tokens.colors.selected_fill)))
                            .hover_style(|style| style.bg(rgb(tokens.colors.hover)))
                            .cursor_pointer()
                            .focusable()
                            .tab_stop(true)
                            .child(title)
                            .on_click(move |_, _, cx| {
                                if let Ok(ticket) =
                                    runtime.panel_act("settings", &json!({"select":id}))
                                {
                                    cx.background_spawn(async move {
                                        let _ = ticket.await;
                                    })
                                    .detach();
                                }
                            }),
                    )
                }),
        )
        .into_any_element()
}

/// Draws the close button's cross, whose symbol needs the frame's window.
#[derive(gpui::IntoElement)]
struct CloseGlyph {
    size: f32,
    ink: u32,
}

impl gpui::RenderOnce for CloseGlyph {
    fn render(self, window: &mut Window, _: &mut gpui::App) -> impl gpui::IntoElement {
        let weight = pm_shell::symbol::Weight::Regular;
        pm_shell::symbol::symbol("xmark", self.size, weight, self.ink, window)
    }
}

fn settings_content(
    view: Entity<crate::v4_view::SurfaceView>,
    sidebar: Value,
    runtime: Arc<Builtins>,
    tokens: pm_design::Tokens,
    controller: WeakEntity<Controller>,
    sheet_focus: gpui::FocusHandle,
    page_focus: gpui::FocusHandle,
) -> gpui::AnyElement {
    let title = sidebar["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|section| section["id"] == sidebar["active"])
        .and_then(|section| section["title"].as_str())
        .unwrap_or("Settings")
        .to_owned();
    let hover = tokens.colors.hover;
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(tokens.settings.header_height))
        .my(px(tokens.space.sm))
        .child(
            div()
                .text_size(px(tokens.typography.heading))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(tokens.colors.text))
                .child(title),
        )
        .child(
            div()
                .id("settings-close")
                .debug_selector(|| "settings-close".into())
                .role(gpui::Role::Button)
                .aria_label("Close Settings")
                .focusable()
                .tab_stop(true)
                .size(px(tokens.metrics.control))
                .rounded(px(tokens.metrics.control_radius))
                .flex()
                .items_center()
                .justify_center()
                .hover_style(move |style| style.bg(rgb(hover)))
                .cursor_pointer()
                .child(CloseGlyph {
                    size: tokens.metrics.symbol_panel,
                    ink: tokens.colors.secondary,
                })
                .on_click(move |_, _, cx| {
                    let _ = controller.update(cx, |v, cx| v.close_settings_sheet(cx));
                }),
        );
    div()
        .size_full()
        .flex()
        .overflow_hidden()
        .rounded(px(tokens.radius.xl))
        .bg(rgb(tokens.colors.panel))
        .track_focus(&sheet_focus)
        .child(settings_navigation(&sidebar, runtime, &tokens))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .px(px(tokens.settings.page_inset))
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .track_focus(&page_focus)
                        .child(view),
                ),
        )
        .into_any_element()
}

impl Controller {
    /// Settings › Project's header for the open project. The poster remains
    /// the project-library poster's own asynchronous work; the panel copes
    /// with `null` until that lane joins the Linux controller.
    pub(crate) fn compile_settings_header(&self) -> Value {
        let Some(published) = &self.published else {
            return Value::Null;
        };
        let path = self.path.as_ref().map(|path| {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            match home
                .as_deref()
                .and_then(|home| path.strip_prefix(home).ok())
            {
                Some(rest) => format!("~/{}", rest.display()),
                None => path.display().to_string(),
            }
        });
        let name = published
            .snapshot
            .root()
            .and_then(|root| root.get("name"))
            .and_then(pm_model::Node::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| "Untitled".into());
        json!({
            "path": path,
            "revealLabel": "Reveal in File Manager",
            "poster": Value::Null,
            "projects": [{"id": published.project, "name": name}],
        })
    }

    /// Settings/Agent with no project open use the shared application runtime.
    /// Project windows use their project runtime instead, as the macOS host does.
    pub(crate) fn ensure_application_runtime(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Arc<Builtins>> {
        if let Some(runtime) = &self.builtins.application_runtime {
            return Some(runtime.clone());
        }
        // A V8 owner thread must never wake GPUI's scheduler directly. As in
        // the project runtime, this controller drains from its own foreground
        // timer and initial mount tickets are polled on a background executor.
        let carry = self.builtins.agent_carry.take();
        let runtime = match Builtins::application(self.kernel.clone(), || {}, carry) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.message = format!("Could not start panels: {error}");
                return None;
            }
        };
        runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        let (environment, open) = crate::compile_agents::environment(self.profile.clone(), cx);
        runtime.set_agent_environment(environment, open);
        runtime.set_agent_notices(crate::notifications::sink(self.window_key));
        let runtime = Arc::new(runtime);
        self.builtins.application_runtime = Some(runtime.clone());
        let runtime_weak = Arc::downgrade(&runtime);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
                let polling = this
                    .update(cx, |controller, cx| {
                        let Some(runtime) = runtime_weak.upgrade() else {
                            return false;
                        };
                        if !controller
                            .builtins
                            .application_runtime
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &runtime))
                        {
                            return false;
                        }
                        controller.drain_application_builtins(&runtime, cx);
                        true
                    })
                    .unwrap_or(false);
                if !polling {
                    break;
                }
            }
        })
        .detach();
        self.update_application_builtins(cx);
        Some(runtime)
    }

    /// Application-runtime facts. Project rows remain the project runtime's;
    /// this runtime's Settings truthfully has no project header.
    pub(crate) fn update_application_builtins(&mut self, cx: &mut Context<Self>) {
        self.sync_keymap();
        crate::compile_agent_clients::ensure(self.profile.clone(), cx);
        let Some(runtime) = self.builtins.application_runtime.clone() else {
            return;
        };
        let agent_clients = crate::compile_agent_clients::fact(cx);
        let facts = json!({
            "time": self.time(),
            "playing": false,
            "skimming": self.skimming.on,
            "shortcuts": self.shortcuts_page,
            "mediaSettings": crate::pro_media::linux_settings_fact(&self.pro_media),
            "storageSettings": self.storage_settings_fact(),
            "settingsHeader": Value::Null,
            "settingsVersion": crate::version::current_version(),
            "agentPopover": false,
            "agentClients": agent_clients,
            "cloud": crate::cloud::fact(cx),
        });
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                for (_, ticket) in runtime.publish() {
                    if let Ok(ticket) = ticket {
                        let _ = pollster::block_on(ticket);
                    }
                }
            })
            .detach();
    }

    pub(crate) fn drain_application_builtins(
        &mut self,
        runtime: &Arc<Builtins>,
        cx: &mut Context<Self>,
    ) {
        if self
            .builtins
            .application_runtime
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, runtime))
        {
            return;
        }
        // Workers cannot wake the main thread, so a task waits for the ticket.
        if let Some(Ok(ticket)) = runtime.publish_speech_changes() {
            let done = cx.background_spawn(async move { pollster::block_on(ticket).is_ok() });
            let runtime = runtime.clone();
            cx.spawn(async move |this, cx| {
                done.await;
                let _ = this.update(cx, |v, cx| v.drain_application_builtins(&runtime, cx));
            })
            .detach();
        }
        let mut mounted = false;
        for publication in runtime.take_publications() {
            self.builtins
                .application_ready
                .insert(publication.panel.clone());
            if let Some(view) = self.builtins.application_views.get(&publication.panel) {
                view.update(cx, |view, cx| view.publish(publication, cx));
            } else {
                self.builtins
                    .application_pending
                    .insert(publication.panel.clone(), publication);
                mounted = true;
            }
        }
        for error in runtime.take_errors() {
            eprintln!("v4: {error}");
        }
        let requests = runtime.take_platform_requests();
        let had_requests = !requests.is_empty();
        self.builtins.application_requests.extend(requests);
        if had_requests {
            self.host.borrow().send_command("v4.platform", vec![]);
        }
        if mounted {
            cx.notify();
        }
    }

    fn start_application_builtin(
        &mut self,
        panel: &str,
        section: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(runtime) = self.ensure_application_runtime(cx) else {
            return;
        };
        self.builtins.application_mounts.insert(panel.to_owned());
        if !self.builtins.application_unparking.insert(panel.to_owned()) {
            return;
        }
        let id = panel.to_owned();
        cx.spawn(async move |this, cx| {
            {
                let runtime = runtime.clone();
                let panel = id.clone();
                let section = section.clone();
                cx.background_executor()
                    .spawn(async move {
                        let mounted = match runtime.mount(&panel) {
                            Ok(ticket) => pollster::block_on(ticket).is_ok(),
                            Err(pm_runtime_v8::Error::Invalid(_)) => true,
                            _ => false,
                        };
                        if mounted {
                            let shown = match &section {
                                Some(section) => runtime.show_section(&panel, section),
                                None => runtime.show(&panel),
                            };
                            if let Ok(ticket) = shown {
                                let _ = pollster::block_on(ticket);
                            }
                        }
                    })
                    .await;
            }
            let _ = this.update(cx, |v, cx| {
                v.builtins.application_unparking.remove(&id);
                v.drain_application_builtins(&runtime, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn settings_view(
        &mut self,
        application: bool,
        runtime: Arc<Builtins>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::v4_view::SurfaceView>> {
        let tokens = self.host.borrow().tokens().clone();
        if application {
            if !self.builtins.application_views.contains_key("settings") {
                let publication = self
                    .builtins
                    .application_pending
                    .remove("settings")
                    .unwrap_or_else(|| Publication {
                        panel: "settings".into(),
                        generation: 0,
                        surface: Arc::new(pm_surface::Surface::default()),
                    });
                let natives = self.builtins.natives.clone();
                let view = cx.new(|cx| {
                    crate::v4_view::SurfaceView::new(
                        runtime,
                        publication,
                        tokens.clone(),
                        natives,
                        window,
                        cx,
                    )
                });
                self.builtins
                    .application_views
                    .insert("settings".into(), view);
            }
            return self.builtins.application_views.get("settings").cloned();
        }
        if !self.builtins.views.contains_key("settings") {
            let publication = self
                .builtins
                .pending
                .remove("settings")
                .unwrap_or_else(|| Publication {
                    panel: "settings".into(),
                    generation: 0,
                    surface: Arc::new(pm_surface::Surface::default()),
                });
            let natives = self.builtins.natives.clone();
            let view = cx.new(|cx| {
                crate::v4_view::SurfaceView::new(
                    runtime,
                    publication,
                    tokens.clone(),
                    natives,
                    window,
                    cx,
                )
            });
            self.builtins.views.insert("settings".into(), view);
        }
        self.builtins.views.get("settings").cloned()
    }

    /// Opens Settings over the project window. On Linux's compile shell the
    /// window panel is a sheet; its rows and reducer are unchanged.
    pub(crate) fn open_settings_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.builtins.settings_modal.is_some() {
            self.refresh_settings_sheet(cx);
            return;
        }
        self.sync_keymap();
        let application = self.session.is_none();
        let page = self.builtins.settings_page.take();
        let runtime = if application {
            let Some(runtime) = self.ensure_application_runtime(cx) else {
                return;
            };
            self.start_application_builtin("settings", page.clone(), cx);
            runtime
        } else {
            let Some(runtime) = self.ensure_builtins_runtime(cx) else {
                return;
            };
            self.start_builtin_with_section("settings", page.clone(), cx);
            self.update_builtins(cx);
            runtime
        };
        let Some(view) = self.settings_view(application, runtime.clone(), window, cx) else {
            return;
        };
        let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
        let modal = self
            .compile_sheet_host
            .borrow()
            .modal()
            .reserve(ModalPlacement::Sheet(owner));
        self.builtins.settings_modal = Some(modal);
        // A field behind the sheet stops taking what is typed, and the first
        // Tab lands on the first control in the active Settings page.
        let _ = self
            .builtins
            .settings_sheet_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(false));
        let page_focus = self
            .builtins
            .settings_page_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(false))
            .clone();
        window.focus(&page_focus, cx);
        self.builtins.settings_sheet_application = application;
        self.pro_media.refresh_usage();
        self.refresh_storage(cx);
        self.present_settings_sheet(view, runtime, cx);
        cx.notify();
    }

    fn present_settings_sheet(
        &mut self,
        view: Entity<crate::v4_view::SurfaceView>,
        runtime: Arc<Builtins>,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.builtins.settings_modal else {
            return;
        };
        let tokens = self.host.borrow().tokens().clone();
        let sidebar = self.builtins.settings_sidebar.clone();
        let width = tokens.settings.window_width;
        let height = tokens.settings.window_default_height;
        let controller = cx.weak_entity();
        let sheet_focus = self
            .builtins
            .settings_sheet_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(false))
            .clone();
        let page_focus = self
            .builtins
            .settings_page_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(false))
            .clone();
        let content = std::rc::Rc::new(move || {
            let content = settings_content(
                view.clone(),
                sidebar.clone(),
                runtime.clone(),
                tokens.clone(),
                controller.clone(),
                sheet_focus.clone(),
                page_focus.clone(),
            );
            gpui::div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(gpui::div().w(px(width)).h(px(height)).child(content))
                .into_any_element()
        });
        self.compile_sheet_host
            .borrow()
            .modal()
            .present(modal, content, cx);
    }

    /// Rebuilds the Settings sheet after its sidebar publication changed.
    pub(crate) fn refresh_settings_sheet(&mut self, cx: &mut Context<Self>) {
        let application = self.builtins.settings_sheet_application;
        let runtime = if application {
            self.builtins.application_runtime.clone()
        } else {
            self.builtins.runtime.clone()
        };
        let view = if application {
            self.builtins.application_views.get("settings").cloned()
        } else {
            self.builtins.views.get("settings").cloned()
        };
        if let (Some(view), Some(runtime)) = (view, runtime) {
            self.present_settings_sheet(view, runtime, cx);
        }
    }

    pub(crate) fn close_settings_sheet(&mut self, cx: &mut Context<Self>) {
        self.cancel_compile_shortcut_recording(cx);
        if let Some(id) = self.builtins.settings_modal.take() {
            self.compile_sheet_host.borrow().modal().dismiss(id, cx);
            cx.notify();
        }
    }

    /// A key pressed while Settings or Export has the window's sheet slot.
    /// Sheets drawn by the sheet and alert presenters scope their own keys.
    pub(crate) fn embedded_sheet_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
        let Some(active) = self.compile_sheet_host.borrow().modal().active(&owner) else {
            return false;
        };
        if self.builtins.settings_modal == Some(active) {
            if self.capture_compile_shortcut_key(event, cx) {
                return true;
            }
            let m = event.keystroke.modifiers;
            if event.keystroke.key == "tab" && !m.platform && !m.control && !m.alt && !m.function {
                if m.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                if let Some(sheet) = self.builtins.settings_sheet_focus.as_ref()
                    && !sheet.contains_focused(window, cx)
                {
                    window.focus(sheet, cx);
                    window.focus_next(cx);
                }
                cx.notify();
                return true;
            }
            let close = event.keystroke.key == "escape"
                && !event.keystroke.modifiers.modified()
                && !window.has_focused_text_input();
            if close {
                self.close_settings_sheet(cx);
            }
            return close;
        }
        if self.builtins.export_modal == Some(active)
            && let Some(view) = self.builtins.views.get("export").cloned()
            && !view.read(cx).holds_keyboard(window, cx)
        {
            return view.update(cx, |view, cx| view.root_key_down(event, window, cx));
        }
        false
    }

    pub(crate) fn settings_sheet_open(&self) -> bool {
        self.builtins.settings_modal.is_some()
    }

    /// Settings panel platform operations owned by the Linux shell.
    pub(crate) fn compile_settings_platform(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Result<Value, String>> {
        match request.operation.as_str() {
            "settings.present" => {
                self.open_settings_sheet(window, cx);
                Some(Ok(Value::Null))
            }
            "settings.close" => {
                self.close_settings_sheet(cx);
                Some(Ok(Value::Null))
            }
            "settings.title" => Some(Ok(Value::Null)),
            "settings.sidebar" => {
                self.builtins.settings_sidebar = request.input.clone();
                self.refresh_settings_sheet(cx);
                cx.notify();
                Some(Ok(Value::Null))
            }
            "settings.reveal" => {
                if let Some(path) = self.path.clone() {
                    crate::platform::reveal(&path);
                }
                Some(Ok(Value::Null))
            }
            "settings.scroll" => {
                let application = self
                    .builtins
                    .application_runtime
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, runtime));
                let view = if application {
                    self.builtins.application_views.get("settings").cloned()
                } else {
                    self.builtins.views.get("settings").cloned()
                };
                if let (Some(view), Some(section)) = (view, request.input["section"].as_str()) {
                    let semantic = format!("settings.section.{section}");
                    view.update(cx, |view, cx| view.scroll_semantic(&semantic, cx));
                }
                Some(Ok(Value::Null))
            }
            "settings.project" => Some(Ok(Value::Null)),
            "media.settings" => {
                self.media_settings(&request.input, cx);
                Some(Ok(Value::Null))
            }
            "storage.settings" => {
                self.storage_settings(&request.input, cx);
                Some(Ok(Value::Null))
            }
            _ => {
                let _ = runtime;
                None
            }
        }
    }

    /// Answers application-runtime platform requests. These are the same
    /// operations as project-window panels, minus project-scoped effects.
    pub(crate) fn application_platform(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(runtime) = self.builtins.application_runtime.clone() else {
            return;
        };
        while let Some(request) = self.builtins.application_requests.pop_front() {
            if !runtime.is_panel_generation(&request.panel, request.generation) {
                runtime.platform_reply(request.id, Ok(Value::Null));
                continue;
            }
            if !self.handle_panel_request(&runtime, &request, window, cx) {
                runtime.platform_reply(request.id, Err(format!("Native service unavailable: {}", request.operation)));
            }
        }
    }

    /// Operations shared by application-owned sheets and docked project panels.
    pub(crate) fn handle_panel_request(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = match request.operation.as_str() {
            "announce" => {
                if let Some(message) = request.input.as_str() {
                    self.note(message.to_owned(), cx);
                }
                Ok(Value::Null)
            }
            "activatePanel" => {
                if let Some(id) = request.input.as_str() {
                    self.host.borrow().send_command(&format!("panel:show:{id}"), vec![]);
                }
                Ok(Value::Null)
            }
            "focus" => {
                let views = if self.builtins.application_runtime.as_ref().is_some_and(|r| Arc::ptr_eq(r, runtime)) {
                    &self.builtins.application_views
                } else {
                    &self.builtins.views
                };
                if let Some(id) = request.input.as_str() && let Some(view) = views.get(&request.panel) {
                    view.update(cx, |view, cx| view.focus_semantic(id, window, cx));
                }
                Ok(Value::Null)
            }
            "command" => {
                let name = request.input["name"].as_str().unwrap_or_default();
                if name.is_empty() {
                    Err("Native command request is missing its command".into())
                } else {
                    let args = request.input["args"].as_array().cloned().unwrap_or_default();
                    self.host.borrow().send_command(name, args);
                    Ok(Value::Null)
                }
            }
            "agent.cut" => {
                self.cut_action(&request.input, cx);
                Ok(Value::Null)
            }
            operation if operation.starts_with("agent.") => {
                self.agent_platform(runtime.clone(), operation, &request.input, cx)
            }
            "agentMenu" => {
                self.compile_agent_menu(runtime, request, cx);
                return true;
            }
            "contextMenu" | "effectMenu" | "fontMenu" | "project.menu" | "partMenu" => {
                self.compile_context_menu(runtime, request, cx);
                return true;
            }
            _ => match self.compile_settings_platform(runtime, request, window, cx) {
                Some(result) => result,
                None => return false,
            },
        };
        runtime.platform_reply(request.id, result);
        true
    }

    fn present_compile_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        options: Vec<Value>,
        entries: Vec<pm_shell::MenuEntry>,
        answer: PanelMenuAnswer,
        cx: &mut Context<Self>,
    ) {
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        self.builtins.panel_menus.insert(
            token.clone(),
            CompilePanelMenu {
                runtime: runtime.clone(),
                request: request.id,
                options,
                panel: request.panel.clone(),
                answer,
            },
        );
        let (x, y) = self.host.borrow().mouse_position();
        let host = self.host.clone();
        let cancel_command = format!("linux.panel.menu.cancel.{token}");
        self.host.borrow().context_menu_with_cancel(
            &entries,
            x,
            y,
            Some(std::rc::Rc::new(move || {
                host.borrow().send_command(&cancel_command, Vec::new());
            })),
        );
        cx.notify();
    }

    pub(crate) fn compile_context_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        let (options, answer) = match request.operation.as_str() {
            "project.menu" => (
                request.input["entries"].as_array().cloned().unwrap_or_default(),
                PanelMenuAnswer::Index,
            ),
            "partMenu" => (crate::studio_panes::part_menu_rows(&request.input), PanelMenuAnswer::Id),
            "effectMenu" => (crate::v4_menu::effect_options(&self.kernel.state()), PanelMenuAnswer::Id),
            "fontMenu" => {
                let current = request.input["current"].as_str().unwrap_or_default();
                let mut families = cx.text_system().all_font_names();
                families.sort_unstable();
                families.dedup();
                let options = families.into_iter().map(|name| {
                    json!({"id": name, "label": name, "checked": name == current})
                }).collect();
                (options, PanelMenuAnswer::Id)
            }
            _ => (request.input.as_array().cloned().unwrap_or_default(), PanelMenuAnswer::Id),
        };
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        let mut index = 0;
        let entries = panel_menu_rows(&options, &token, &mut index);
        self.present_compile_menu(runtime, request, options, entries, answer, cx);
    }

    pub(crate) fn compile_agent_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        if request.input["refresh"] == true {
            if let Some(menu) = self
                .builtins
                .panel_menus
                .values_mut()
                .find(|menu| menu.panel == "agent")
            {
                menu.options = request.input["options"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }
        let options = request.input["options"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if options.is_empty() {
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        let stale: Vec<String> = self
            .builtins
            .panel_menus
            .iter()
            .filter(|(_, menu)| menu.panel == "agent")
            .map(|(token, _)| token.clone())
            .collect();
        for stale in stale {
            if let Some(menu) = self.builtins.panel_menus.remove(&stale) {
                menu.runtime.platform_reply(menu.request, Ok(Value::Null));
            }
        }
        let entries = agent_menu_rows(&options, &token);
        self.present_compile_menu(
            runtime,
            request,
            options,
            entries,
            PanelMenuAnswer::AgentValue,
            cx,
        );
    }

    /// A row or cancellation of the shell popup answering a panel chooser.
    pub(crate) fn compile_panel_menu_command(
        &mut self,
        command: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(token) = command.strip_prefix("linux.panel.menu.cancel.") {
            if let Some(menu) = self.builtins.panel_menus.remove(token) {
                menu.runtime.platform_reply(menu.request, Ok(Value::Null));
            }
            return true;
        }
        let Some((token, index)) = command
            .strip_prefix("linux.panel.menu.")
            .and_then(|rest| rest.rsplit_once('.'))
            .and_then(|(token, index)| index.parse::<usize>().ok().map(|index| (token, index)))
        else {
            return false;
        };
        let Some(menu) = self.builtins.panel_menus.remove(token) else {
            return true;
        };
        let value = crate::v4_menu::menu_item(&menu.options, index)
            .map(|item| match menu.answer {
                PanelMenuAnswer::Index => json!(index),
                PanelMenuAnswer::Id => item["id"].clone(),
                PanelMenuAnswer::AgentValue => item["value"].clone(),
            })
            .unwrap_or(Value::Null);
        menu.runtime.platform_reply(menu.request, Ok(value));
        cx.notify();
        true
    }
}
