//! Window ▸ Background Tasks (⌘9; design surfaces/tasks-storage.md and the
//! pro-media review): exports and proxy/optimized media work, one row each,
//! with progress, Pause/Resume and Cancel. Right-click sets a task's
//! priority (an NSMenu), as plan section 1 asks; the row order stays the
//! queue's, so priority never reorders what a person is reading.
#[cfg(target_os = "macos")]
use crate::pro_media::{ProMedia, TaskAction};
use gpui::{prelude::*, *};
use pm_promedia::tasks::{ProgressUnit, Task, TaskProgress, TaskState};
#[cfg(target_os = "macos")]
use pm_shell::tokens;
use pm_shell::{
    kit::{Kit, Recipes},
    motion::Motion,
};
#[cfg(target_os = "linux")]
fn tokens() -> pm_design::Tokens {
    pm_shell::scale().clone()
}
use std::sync::Arc;
#[cfg(target_os = "macos")]
use {pm_promedia::tasks::BackgroundTasks, std::sync::Mutex};

#[cfg(target_os = "macos")]
pub struct TasksWindow {
    motion: Motion<u64>,
    pro: Arc<ProMedia>,
    exports: Arc<Mutex<BackgroundTasks>>,
}

pub const TITLE: &str = "Background Tasks";
const EMPTY_TITLE: &str = "No Background Tasks";
const EMPTY_LINE: &str = "Exports and media optimisation appear here.";
/// Priority choices on a task's context menu.
const PRIORITIES: [(&str, i32); 3] = [("High", 10), ("Normal", 0), ("Low", -10)];

fn units(unit: Option<ProgressUnit>) -> &'static str {
    match unit {
        Some(ProgressUnit::Frames) => "frames",
        Some(ProgressUnit::Items) => "items",
        Some(ProgressUnit::Seconds) => "seconds",
        Some(ProgressUnit::Bytes) | None => "",
    }
}

#[cfg(target_os = "macos")]
fn byte_size(n: u64) -> String {
    crate::pro_media::bytes(n)
}

#[cfg(target_os = "linux")]
fn byte_size(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.0} MB", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.0} KB", n / 1e3)
    } else {
        format!("{n} bytes")
    }
}

/// The detail line under a task's title.
pub fn detail(task: &Task) -> String {
    let p = task.presentation();
    if let Some(word) = p.transition_label {
        return word.into();
    }
    match task.state {
        TaskState::Queued => "Waiting…".into(),
        TaskState::Paused => "Paused".into(),
        TaskState::Cancelled => "Cancelled".into(),
        TaskState::Completed => match task.kind {
            pm_promedia::tasks::TaskKind::Export => "Exported".into(),
            pm_promedia::tasks::TaskKind::Render => "Rendered".into(),
            pm_promedia::tasks::TaskKind::Import => "Imported".into(),
            pm_promedia::tasks::TaskKind::Captions => "Added".into(),
            _ => "Created".into(),
        },
        TaskState::Failed => p.error_message.unwrap_or("").into(),
        _ => match p.progress {
            TaskProgress::Indeterminate { .. } => "Working…".into(),
            TaskProgress::Determinate {
                completed,
                total,
                unit: Some(ProgressUnit::Bytes),
            } => format!("{} of {}", byte_size(completed), byte_size(total)),
            TaskProgress::Determinate {
                completed,
                total,
                unit,
            } => format!("{completed} of {total} {}", units(unit)),
        },
    }
}

#[cfg(target_os = "macos")]
impl TasksWindow {
    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }
    /// Media tasks act through the service. Every other row is cancelled by
    /// kind and task id, never "whichever job this window has": a Render
    /// Selection row asks its task to stop (its follower stops the child); an
    /// export, the person's or an agent's, cancels exactly that export. Neither
    /// has a pause.
    fn act(&self, media: bool, id: pm_promedia::tasks::TaskId, action: TaskAction) {
        if media {
            let _ = self.pro.act(id, action);
        } else if action == TaskAction::Cancel {
            let tasks = crate::export_coordinator::tasks();
            let mut tasks = tasks.lock().unwrap();
            match tasks.get(id).map(|t| t.kind.clone()) {
                Some(pm_promedia::tasks::TaskKind::Render) => {
                    let _ = tasks.cancel(id);
                }
                Some(
                    pm_promedia::tasks::TaskKind::Export | pm_promedia::tasks::TaskKind::Captions,
                ) => {
                    drop(tasks);
                    crate::export_coordinator::cancel_export(id);
                }
                _ => {}
            }
        }
    }

    fn row(
        &self,
        task: &Task,
        kit: &Kit,
        media: bool,
        window_rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let t = tokens();
        let (c, m) = (&t.colors, &t.metrics);
        let p = task.presentation();
        let id = task.id;
        let failed = task.state == TaskState::Failed;
        let share = match p.progress {
            TaskProgress::Determinate {
                completed, total, ..
            } if !task.state.terminal() => Some(completed as f32 / total.max(1) as f32),
            _ => None,
        };
        let button =
            |label: &'static str, enabled: bool, action: TaskAction, cx: &mut Context<Self>| {
                kit.icon_button(
                    format!("{label}-{}-{}", media, id.0),
                    match action {
                        TaskAction::Resume => "play.circle",
                        TaskAction::Pause => "pause.circle",
                        _ => "xmark.circle.fill",
                    },
                    label,
                    false,
                )
                .when(!enabled, |d| kit.disabled(d))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |v, _, _, cx| {
                        v.act(media, id, action);
                        cx.notify();
                    }))
                })
            };
        let mut trailing = div().flex().flex_none().gap(px(m.gap));
        if media && let Some(label) = p.pause_resume_label {
            let action = if label == "Resume" {
                TaskAction::Resume
            } else {
                TaskAction::Pause
            };
            trailing = trailing.child(button(label, p.pause_resume_enabled, action, cx));
        }
        if !task.state.terminal() {
            trailing = trailing.child(button("Cancel", p.cancel_enabled, TaskAction::Cancel, cx));
        }
        let row = div()
            .id(SharedString::from(format!("task-{media}-{}", id.0)))
            .flex()
            .items_center()
            .gap(px(m.inset))
            .py(px(m.gap))
            .when(media, |row| {
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |_, _, window, cx| {
                        let options: Vec<serde_json::Value> = PRIORITIES
                        .iter()
                        .map(|(label, _)| serde_json::json!({"label": format!("{label} Priority")}))
                        .collect();
                        let entity = cx.entity().downgrade();
                        crate::v4_native::menu(window, &options, cx, move |chosen, cx| {
                            if let Some(index) = chosen
                                && let Some((_, priority)) = PRIORITIES.get(index)
                            {
                                let _ = entity.update(cx, |v, cx| {
                                    v.act(media, id, TaskAction::Priority(*priority));
                                    cx.notify();
                                });
                            }
                        });
                    }),
                )
            })
            .child(kit.symbol(
                if matches!(
                    task.kind,
                    pm_promedia::tasks::TaskKind::Export | pm_promedia::tasks::TaskKind::Render
                ) {
                    "film"
                } else {
                    "bolt.horizontal"
                },
                m.symbol_panel,
                pm_shell::symbol::Weight::Regular,
                c.secondary,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(m.gap / 2.))
                    .child(div().truncate().child(if p.title.is_empty() {
                        p.kind_label.to_owned()
                    } else {
                        p.title.to_owned()
                    }))
                    .when(!task.state.terminal(), |d| d.child(kit.progress(share)))
                    .child(
                        div()
                            .text_role(&t, pm_design::Text::Caption)
                            .text_color(rgb(if failed { c.danger } else { c.secondary }))
                            .child(
                                media
                                    .then(|| self.pro.waiting(id))
                                    .flatten()
                                    .unwrap_or_else(|| detail(task)),
                            ),
                    ),
            )
            .child(trailing);
        window_rows.push(row.into_any_element());
    }
}

#[cfg(target_os = "macos")]
impl Render for TasksWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.frame(window);
        let t = tokens();
        let kit = Kit::new(&t, &self.motion, Self::motion, window, cx);
        let exports = self.exports.lock().unwrap().all();
        let media = self.pro.snapshot();
        let mut rows = Vec::new();
        for task in &exports {
            self.row(task, &kit, false, &mut rows, cx);
        }
        for task in &media {
            self.row(task, &kit, true, &mut rows, cx);
        }
        let body = div()
            .id("background-tasks")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .when(rows.is_empty(), |d| {
                d.items_center().justify_center().child(kit.empty_state(
                    "checkmark.circle",
                    EMPTY_TITLE,
                    EMPTY_LINE,
                ))
            })
            .children(rows);
        kit.utility_window(TITLE, body.into_any_element(), vec![])
    }
}

#[cfg(target_os = "macos")]
impl crate::session::Controller {
    /// Window ▸ Background Tasks.
    pub(crate) fn open_tasks_window(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = cx
            .windows()
            .into_iter()
            .find(|w| w.downcast::<TasksWindow>().is_some())
        {
            let _ = window.update(cx, |_, w, _| w.activate());
            return;
        }
        let t = tokens();
        let pro = self.pro_media.clone();
        let exports = self.builtins.export_tasks.clone();
        let mut entity = None;
        let _ = cx.open_window(
            WindowOptions::new()
                .titlebar(Some(TitlebarOptions {
                    title: Some(TITLE.into()),
                    ..Default::default()
                }))
                .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
                    point(px(t.metrics.toolbar), px(t.metrics.toolbar)),
                    size(px(t.metrics.palette_width), px(t.metrics.palette_height)),
                )))),
            |_, cx| {
                let watched = exports.clone();
                let view = cx.new(|cx| {
                    // Exports progress on workers (the person's and agents'):
                    // redraw when the list changes, while the window is open.
                    cx.spawn(async move |this, cx| {
                        let mut seen = None;
                        loop {
                            let now = watched.lock().unwrap().sequence();
                            if seen != Some(now) {
                                seen = Some(now);
                                if this.update(cx, |_, cx| cx.notify()).is_err() {
                                    return;
                                }
                            }
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(250))
                                .await;
                        }
                    })
                    .detach();
                    TasksWindow {
                        motion: Motion::default(),
                        pro,
                        exports,
                    }
                });
                entity = Some(view.clone());
                view
            },
        );
        self.tasks_window = entity;
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxTaskSource {
    Export,
    Captions,
    Media,
    Render,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq)]
struct LinuxTaskRow {
    id: u64,
    /// The durable queue allocates this row's id; task-owner rows allocate
    /// theirs in their own lane. The two spaces overlap, so cancellation and
    /// element identity must never mix them.
    queue: bool,
    source: LinuxTaskSource,
    name: String,
    status: String,
    progress: f64,
    error: String,
    path: String,
}

#[cfg(target_os = "linux")]
fn linux_rows(projection: &serde_json::Value) -> Vec<LinuxTaskRow> {
    projection
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(LinuxTaskRow {
                id: row.get("id")?.as_u64()?,
                queue: true,
                source: LinuxTaskSource::Export,
                name: row
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Untitled")
                    .to_owned(),
                status: row
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Pending")
                    .to_owned(),
                progress: row
                    .get("progress")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.)
                    .clamp(0., 1.),
                error: row
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                path: row
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn linux_background_row(task: &pm_promedia::tasks::Task, source: LinuxTaskSource) -> LinuxTaskRow {
    use pm_promedia::tasks::TaskState;
    let (status, progress) = match task.state {
        TaskState::Queued | TaskState::Paused | TaskState::PauseRequested => ("Pending", 0.),
        TaskState::Running | TaskState::CancelRequested => (
            "Rendering",
            if task.total == 0 {
                0.
            } else {
                task.completed as f64 / task.total as f64
            },
        ),
        TaskState::Completed => ("Done", 1.),
        TaskState::Cancelled => ("Cancelled", 0.),
        TaskState::Failed => ("Failed", 0.),
    };
    LinuxTaskRow {
        id: task.id.0,
        queue: false,
        source,
        name: task.title.clone(),
        status: status.into(),
        progress: progress.clamp(0., 1.),
        error: task
            .presentation()
            .error_message
            .unwrap_or_default()
            .to_owned(),
        path: String::new(),
    }
}

#[cfg(target_os = "linux")]
fn linux_media_rows(tasks: &[pm_promedia::tasks::Task]) -> Vec<LinuxTaskRow> {
    tasks
        .iter()
        .map(|task| linux_background_row(task, LinuxTaskSource::Media))
        .collect()
}

/// Export, captions and render-cache jobs use one task owner.
#[cfg(target_os = "linux")]
fn linux_shared_rows(tasks: &pm_promedia::tasks::BackgroundTasks) -> Vec<LinuxTaskRow> {
    tasks
        .iter()
        .map(|task| {
            let source = match task.kind {
                pm_promedia::tasks::TaskKind::Captions => LinuxTaskSource::Captions,
                pm_promedia::tasks::TaskKind::Render => LinuxTaskSource::Render,
                _ => LinuxTaskSource::Export,
            };
            linux_background_row(task, source)
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn linux_detail(row: &LinuxTaskRow) -> String {
    let captions = row.source == LinuxTaskSource::Captions;
    let media = row.source == LinuxTaskSource::Media;
    let render = row.source == LinuxTaskSource::Render;
    match row.status.as_str() {
        "Pending" => "Waiting…".into(),
        "Rendering" if captions => format!("Transcribing · {:.0}%", row.progress * 100.),
        "Rendering" if media => format!("Generating · {:.0}%", row.progress * 100.),
        "Rendering" if render => format!("Rendering · {:.0}%", row.progress * 100.),
        "Rendering" => format!("Exporting · {:.0}%", row.progress * 100.),
        "Interrupted" => "Interrupted".into(),
        "Done" if captions => "Captions generated".into(),
        "Done" if media => "Generated".into(),
        "Done" if render => "Rendered".into(),
        "Done" => "Exported".into(),
        "Cancelled" => "Cancelled".into(),
        "Failed" if !row.error.is_empty() => row.error.clone(),
        "Failed" if captions => "Caption generation failed".into(),
        "Failed" if media => "Media generation failed".into(),
        "Failed" if render => "Render failed".into(),
        "Failed" => "Export failed".into(),
        _ => "Working…".into(),
    }
}

/// Linux's Background Tasks window. Export work is projected from the same
/// durable render queue the export panel uses; pro-media rows come from the
/// editor's generation service. Real-controller export, captions and
/// render-cache rows also come from the shared task owner.
#[cfg(target_os = "linux")]
pub struct LinuxTasksWindow {
    motion: Motion<u64>,
    store: crate::render_queue::Store,
    publish: Arc<dyn Fn(&crate::render_queue::Queue) + Send + Sync>,
    rows: Vec<LinuxTaskRow>,
    pro_media: Arc<crate::pro_media::ProMedia>,
    _watch: Option<gpui::Task<()>>,
}

#[cfg(target_os = "linux")]
fn cancel_shared_export(id: u64) {
        if !crate::export_coordinator::cancel_export(pm_promedia::tasks::TaskId(id)) {
            let _ = crate::export_coordinator::tasks()
                .lock()
                .unwrap()
                .cancel(pm_promedia::tasks::TaskId(id));
        }
}

#[cfg(target_os = "linux")]
impl LinuxTasksWindow {
    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn queue_action(&self, id: u64, action: &'static str, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let publish = self.publish.clone();
        cx.spawn(async move |_, cx| {
            let _ = cx
                .background_executor()
                .spawn(async move {
                    pollster::block_on(store.run(move |queue| {
                        let result = queue.action(id, action);
                        if result.is_ok() {
                            publish(queue);
                        }
                        result
                    }))
                })
                .await;
        })
        .detach();
    }

    fn cancel(&self, id: u64, source: LinuxTaskSource, queue_row: bool, cx: &mut Context<Self>) {
        if queue_row {
            // The durable queue owns this id. Its cancellation reaches a
            // running export through the queue's own cancellation watch.
            // Never touch task-owner lanes: their overlapping ids are
            // different work.
            self.queue_action(id, "cancel", cx);
            return;
        }
        if source == LinuxTaskSource::Media {
            let _ = self.pro_media.act(
                pm_promedia::tasks::TaskId(id),
                crate::pro_media::TaskAction::Cancel,
            );
            return;
        }
        cancel_shared_export(id);
    }

    fn watch(
        store: crate::render_queue::Store,
        pro_media: Arc<crate::pro_media::ProMedia>,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            let mut shown = None;
            loop {
                let read = store.clone();
                let projection = cx
                    .background_executor()
                    .spawn(async move {
                        pollster::block_on(read.run(|queue| Ok(queue.projection())))
                    })
                    .await
                    .unwrap_or_else(|_| serde_json::json!([]));
                let mut rows = linux_media_rows(&pro_media.snapshot());
                rows.extend(linux_shared_rows(
                    &crate::export_coordinator::tasks().lock().unwrap(),
                ));
                rows.extend(linux_rows(&projection));
                if shown.as_ref() != Some(&rows) {
                    shown = Some(rows.clone());
                    if this
                        .update(cx, |view, cx| {
                            view.rows = rows;
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
        })
    }
}

#[cfg(target_os = "linux")]
impl Render for LinuxTasksWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.frame(window);
        let t = tokens();
        let kit = Kit::new(&t, &self.motion, Self::motion, window, cx);
        let (c, m) = (&t.colors, &t.metrics);
        let hover = c.hover;
        let mut rows = Vec::new();
        for (idx, task) in self.rows.iter().enumerate() {
            let id = task.id;
            let queue_row = task.queue;
            let source = task.source;
            let active = matches!(task.status.as_str(), "Pending" | "Rendering");
            let failed = task.status == "Failed";
            let interrupted = task.status == "Interrupted";
            let done = task.status == "Done";
            let mut trailing = div().flex().flex_none().items_center().gap(px(t.space.xs));
            if active {
                trailing = trailing.child(
                    kit.icon_button(
                        format!("cancel-task-{id}"),
                        "xmark",
                        "Cancel",
                        false,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.cancel(id, source, queue_row, cx);
                    })),
                );
            } else if queue_row && interrupted {
                trailing = trailing.child(
                    kit.icon_button(
                        format!("retry-task-{id}"),
                        "arrow.clockwise",
                        "Retry",
                        false,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.queue_action(id, "retry", cx);
                    })),
                );
            } else if done && !task.path.is_empty() {
                let path = task.path.clone();
                trailing = trailing.child(
                    kit.icon_button(
                        format!("reveal-task-{id}"),
                        "folder",
                        "Reveal in File Manager",
                        false,
                    )
                    .on_click(move |_, _, _| {
                        crate::platform::reveal(std::path::Path::new(&path));
                    }),
                );
            }
            if idx > 0 {
                rows.push(
                    div()
                        .h(px(m.border))
                        .mx(px(t.space.lg))
                        .bg(rgb(c.hairline))
                        .into_any_element(),
                );
            }
            let icon_color = if failed {
                c.danger
            } else if done {
                c.success
            } else {
                c.secondary
            };
            let icon = if failed {
                "exclamationmark.triangle.fill"
            } else if done {
                "checkmark.circle.fill"
            } else if source == LinuxTaskSource::Captions {
                "waveform"
            } else if source == LinuxTaskSource::Render {
                "square.stack.3d.up"
            } else {
                "film"
            };
            rows.push(
                div()
                    .id(SharedString::from(format!(
                        "linux-task-{}{}-{id}",
                        match source {
                            LinuxTaskSource::Export => "export",
                            LinuxTaskSource::Captions => "captions",
                            LinuxTaskSource::Media => "media",
                            LinuxTaskSource::Render => "render",
                        },
                        if queue_row { "-queue" } else { "" },
                    )))
                    .flex()
                    .items_center()
                    .min_h(px(m.export_job_row))
                    .gap(px(t.space.lg))
                    .px(px(t.space.lg))
                    .py(px(t.space.md))
                    .hover_style(move |s| s.bg(rgb(hover)))
                    .child(kit.symbol(
                        icon,
                        m.symbol_panel,
                        pm_shell::symbol::Weight::Regular,
                        icon_color,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(t.space.xs))
                            .child(
                                div()
                                    .truncate()
                                    .text_role(&t, pm_design::Text::Reading)
                                    .text_color(rgb(c.text))
                                    .child(task.name.clone()),
                            )
                            .when(active, |d| {
                                d.child(kit.progress(Some(task.progress as f32)))
                            })
                            .child(
                                div()
                                    .truncate()
                                    .text_role(&t, pm_design::Text::Caption)
                                    .text_color(rgb(if failed { c.danger } else { c.muted }))
                                    .child(if done && !task.path.is_empty() {
                                        format!("{} · {}", linux_detail(task), task.path)
                                    } else {
                                        linux_detail(task)
                                    }),
                            ),
                    )
                    .child(trailing)
                    .into_any_element(),
            );
        }
        let body = div()
            .id("background-tasks")
            .debug_selector(|| "background-tasks".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .px(px(t.space.xl))
            .when(rows.is_empty(), |d| {
                d.items_center().justify_center().child(kit.empty_state(
                    "checkmark.circle",
                    EMPTY_TITLE,
                    EMPTY_LINE,
                ))
            })
            .when(!rows.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .rounded(px(t.radius.lg))
                        .bg(rgb(c.fill))
                        .border_1()
                        .border_color(rgb(c.hairline))
                        .overflow_hidden()
                        .children(rows),
                )
            });
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(t.space.md))
            .px(px(t.space.xl))
            .pt(px(t.space.xl))
            .pb(px(t.space.lg))
            .child(
                div()
                    .text_role(&t, pm_design::Text::Heading)
                    .text_color(rgb(c.text))
                    .child(TITLE),
            )
            .child(
                kit.icon_button("tasks-close-top", "xmark", "Close", false)
                    .on_click(|_, window, _| window.remove_window()),
            );
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap(px(t.space.md))
            .px(px(t.space.xl))
            .py(px(t.space.lg))
            .border_t_1()
            .border_color(rgb(c.hairline))
            .child(
                kit.button("tasks-close", "Close", pm_shell::kit::Button::Neutral, None, None)
                    .on_click(|_, window, _| window.remove_window()),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(c.panel))
            .text_color(rgb(c.text))
            .text_role(&t, pm_design::Text::Body)
            .font_family(pm_design::TEXT_FONT)
            .child(header)
            .child(body)
            .child(footer)
    }
}

/// Window ▸ Background Tasks on Linux.
#[cfg(target_os = "linux")]
pub(crate) fn open_linux(
    profile: &std::path::Path,
    pro_media: Arc<crate::pro_media::ProMedia>,
    cx: &mut App,
    publish: Arc<dyn Fn(&crate::render_queue::Queue) + Send + Sync>,
) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<LinuxTasksWindow>().is_some())
    {
        let _ = window.update(cx, |_, w, _| w.activate());
        return;
    }
    let t = tokens();
    let store = crate::render_queue::store(profile);
    let _ = cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(TITLE.into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(t.metrics.toolbar), px(t.metrics.toolbar)),
                size(px(t.metrics.palette_width), px(t.metrics.palette_height)),
            ))),
            app_id: Some(pm_shell::linux::APP_ID.into()),
            ..Default::default()
        },
        move |_, cx| {
            cx.new(|cx| {
                let watch = LinuxTasksWindow::watch(store.clone(), pro_media.clone(), cx);
                LinuxTasksWindow {
                    motion: Motion::default(),
                    store,
                    publish,
                    rows: vec![],
                    pro_media,
                    _watch: Some(watch),
                }
            })
        },
    );
}

#[cfg(test)]
mod tests {
    use super::detail;
    use pm_promedia::tasks::{BackgroundTasks, ProgressUnit, TaskKind, TaskSpec};

    /// The detail line reads as the review specifies for each state.
    #[test]
    fn detail_lines_follow_the_task_states() {
        let mut q = BackgroundTasks::default();
        let id = q
            .enqueue(
                "main".into(),
                "p".into(),
                TaskSpec {
                    title: "Clip".into(),
                    kind: TaskKind::Proxy,
                    unit: ProgressUnit::Frames,
                    priority: 0,
                    total: 300,
                },
            )
            .unwrap();
        assert_eq!(detail(q.get(id).unwrap()), "Waiting…");
        let ticket = q.start_next().unwrap();
        q.progress(ticket, 128, 300).unwrap();
        assert_eq!(detail(q.get(id).unwrap()), "128 of 300 frames");
        q.pause(id).unwrap();
        assert_eq!(detail(q.get(id).unwrap()), "Pausing…");
        q.settle_control(ticket).unwrap();
        assert_eq!(detail(q.get(id).unwrap()), "Paused");
        q.resume(id).unwrap();
        let ticket = q.start_next().unwrap();
        q.finish(ticket, Ok(())).unwrap();
        assert_eq!(detail(q.get(id).unwrap()), "Created");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_projection_rows_keep_queue_state_and_progress() {
        let rows = super::linux_rows(&serde_json::json!([
            {"id": 7, "name": "Opening", "status": "Rendering", "progress": 0.42,
             "path": "/tmp/opening.mp4", "error": ""},
            {"id": 8, "name": "Broken", "status": "Failed", "progress": 0.5,
             "path": "/tmp/broken.mp4", "error": "encoder stopped"}
        ]));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, 7);
        assert_eq!(super::linux_detail(&rows[0]), "Exporting · 42%");
        assert_eq!(super::linux_detail(&rows[1]), "encoder stopped");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn queue_and_owner_rows_never_share_a_cancellation_identity() {
        // Both lanes allocate small integer ids independently; the row must
        // carry which one owns its id or Cancel can stop unrelated work.
        let queue_rows = super::linux_rows(&serde_json::json!([
            {"id": 1, "name": "Queued", "status": "Rendering", "progress": 0.1}
        ]));
        assert!(queue_rows[0].queue);
        let mut tasks = BackgroundTasks::default();
        tasks
            .enqueue(
                "main".into(),
                "p".into(),
                TaskSpec {
                    title: "Running".into(),
                    kind: TaskKind::Export,
                    unit: ProgressUnit::Frames,
                    priority: 0,
                    total: 10,
                },
            )
            .unwrap();
        let owner_rows = super::linux_shared_rows(&tasks);
        assert!(!owner_rows[0].queue);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_caption_rows_project_queue_state_and_cancellation() {
        use pm_promedia::tasks::{BackgroundTasks, TaskKind, TaskSpec};
        let mut tasks = BackgroundTasks::default();
        let id = tasks
            .enqueue(
                "main".into(),
                "project".into(),
                TaskSpec {
                    title: "Interview".into(),
                    kind: TaskKind::Captions,
                    unit: pm_promedia::tasks::ProgressUnit::Seconds,
                    priority: 0,
                    total: 10,
                },
            )
            .unwrap();
        let ticket = tasks.start_next().unwrap();
        tasks.progress(ticket, 4, 10).unwrap();
        let rows = super::linux_shared_rows(&tasks);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, super::LinuxTaskSource::Captions);
        assert_eq!(rows[0].name, "Interview");
        assert_eq!(rows[0].progress, 0.4);
        tasks.cancel(id).unwrap();
        tasks.settle_control(ticket).unwrap();
        let rows = super::linux_shared_rows(&tasks);
        assert_eq!(rows[0].status, "Cancelled");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn linux_tasks_window_presents_projection_rows_headlessly(cx: &mut gpui::TestAppContext) {
        let temporary = tempfile::tempdir().unwrap();
        let store = crate::render_queue::store(temporary.path());
        let input = serde_json::json!({
            "name": "Opening Sequence",
            "destination": temporary.path().join("opening.mp4"),
            "options": {"format": "mp4"}
        });
        let id = pollster::block_on(store.run(move |queue| queue.add(input))).unwrap();
        pollster::block_on(store.run(move |queue| {
            queue.progress(id, 0.5);
            Ok(())
        }))
        .unwrap();
        let projection = pollster::block_on(store.run(|queue| Ok(queue.projection()))).unwrap();
        let rows = super::linux_rows(&projection);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Opening Sequence");
        assert_eq!(rows[0].progress, 0.5);
        let pro_media = std::sync::Arc::new(crate::pro_media::ProMedia::new(
            temporary.path().join("profile"),
            temporary.path().join("objects"),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ));
        let (_view, vcx) = cx.add_window_view(|_, _| super::LinuxTasksWindow {
            motion: Default::default(),
            store,
            publish: std::sync::Arc::new(|_| {}),
            rows,
            pro_media,
            _watch: None,
        });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(gpui::size(gpui::px(560.), gpui::px(420.)));
        vcx.simulate_frame();
        assert!(
            vcx.debug_bounds("background-tasks").is_some(),
            "background tasks surface was not painted"
        );
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
#[ignore = "writes synthetic review captures"]
fn capture_utility_tasks() {
    for empty in [false, true] {
        let profile = tempfile::tempdir().unwrap();
        let pro = Arc::new(ProMedia::new(
            profile.path().into(),
            profile.path().join("objects"),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ));
        let mut exports = BackgroundTasks::default();
        if !empty {
            let _id = exports
                .enqueue(
                    "main".into(),
                    "synthetic".into(),
                    pm_promedia::tasks::TaskSpec {
                        title: "Opening Sequence".into(),
                        kind: pm_promedia::tasks::TaskKind::Export,
                        unit: ProgressUnit::Frames,
                        priority: 0,
                        total: 300,
                    },
                )
                .unwrap();
            let ticket = exports.start_next().unwrap();
            exports.progress(ticket, 128, 300).unwrap();
        }
        crate::utility_capture_tests::capture(
            if empty { "tasks-empty" } else { "tasks" },
            |_, cx| {
                cx.new(|_| TasksWindow {
                    motion: Motion::default(),
                    pro,
                    exports: Arc::new(Mutex::new(exports)),
                })
            },
        );
    }
}
