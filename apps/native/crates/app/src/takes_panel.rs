//! Window ▸ Panels ▸ Takes (S103) over pm-services `surface_backing::projects`:
//! named versions of the open project, newest first. Save Take records the
//! project as it stands; clicking a take restores it as one Undo step;
//! right-click offers Restore and Delete. Takes live in the library's `takes`
//! store (v1's), which the kernel reads and replaces only while it still
//! holds what this panel read. Reads, snapshots and writes run off the main
//! thread.
use gpui::{prelude::*, *};
use pm_kernel::{
    Call, KernelHandle, Published,
    session::{ShellCall, ShellReply},
};
use pm_services::surface_backing::{
    RecordHost, Records, Session,
    projects::{self, TakeRestoreHost},
};
use serde_json::{Value, json};
use std::sync::Arc;

/// One take of the open project, as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub at: f64,
}
#[derive(Default)]
pub struct State {
    /// The project these rows belong to, and the whole store as read.
    project: Option<String>,
    rows: Vec<Row>,
    all: Arc<Vec<Value>>,
    loading: bool,
    busy: bool,
    pub status: String,
}

impl State {
    pub fn idle(&self) -> bool {
        !self.loading && !self.busy
    }
}

pub(crate) fn panel<H: TakesPanelController>(
    v: &mut H,
    id: &str,
    bounds: pm_shell::layout::Rect,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    (id == "takes").then(|| render(v, bounds, cx))
}

/// The document's own `id` (what a take's snapshot carries), which is not
/// the kernel's session key for a file project.
pub fn document_id(p: &Published) -> Option<String> {
    let root = p.snapshot.root()?;
    match root.get("id")?.kind() {
        pm_model::NodeKind::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}
/// The open project's takes: a take names its project (`project`), or, for
/// takes v1 saved, its snapshot's `id` does.
pub fn rows_for(all: &[Value], project: &str) -> Vec<Row> {
    all.iter()
        .filter(|take| {
            take["project"].as_str().map_or_else(
                || {
                    take["json"]
                        .as_str()
                        .and_then(|json| serde_json::from_str::<Value>(json).ok())
                        .is_some_and(|p| p["id"] == project)
                },
                |owner| owner == project,
            )
        })
        .filter_map(|take| {
            Some(Row {
                id: take["id"].as_str()?.to_owned(),
                label: take["label"].as_str()?.to_owned(),
                at: take["at"].as_f64()?,
            })
        })
        .collect()
}

fn kernel_value(value: &pm_model::Value) -> Value {
    pm_model::json::to_serde(value).unwrap_or(Value::Null)
}
fn model_value(value: &Value) -> Option<pm_model::Value> {
    pm_model::json::from_serde(value).ok()
}
/// Route Save Take independently of native window construction.
pub(crate) fn dispatch(command: &str, save: impl FnOnce()) -> bool {
    if command != "native.saveTake" {
        return false;
    }
    save();
    true
}
/// Records the project as it stands as a new take named `label`.
pub fn save(kernel: &KernelHandle, p: &Published, label: String) -> Result<String, String> {
    let root = p.snapshot.root().ok_or("No project is open.")?;
    let snapshot = pm_model::json::to_canonical_string(root);
    let before = Records {
        revision: 0,
        entries: read(kernel)?,
    };
    let mut take =
        projects::take_record(format!("t{}", unique()), label.clone(), now_ms(), snapshot);
    take["project"] = json!(document_id(p).ok_or("This project has no id.")?);
    projects::save_take(&mut Store(kernel), &before, take)
        .map_err(|e| e.diagnostic().to_string())?;
    Ok(label)
}
/// Save without opening Takes; read the store so the default name is current.
pub fn save_default(kernel: &KernelHandle, p: &Published) -> Result<String, String> {
    let project = document_id(p).ok_or("This project has no id.")?;
    let count = rows_for(&read(kernel)?, &project).len();
    save(kernel, p, format!("Take {}", count + 1))
}
/// Restores `row` over the project `p` shows, as one Undo step.
pub fn restore(
    kernel: &KernelHandle,
    p: &Published,
    all: &[Value],
    row: &Row,
) -> Result<String, String> {
    let session = Session {
        project: p.project.clone(),
        incarnation: p.snapshot.doc_id,
    };
    let records = Records {
        revision: 0,
        entries: all.to_vec(),
    };
    let mut host = Restorer {
        kernel,
        document: document_id(p).ok_or("This project has no id.")?,
        label: format!("Restore {}", row.label),
    };
    projects::restore_take(&mut host, &session, p.revision(), &records, &row.id)
        .map_err(|e| e.diagnostic().to_string())?;
    Ok(row.label.clone())
}
pub fn delete(kernel: &KernelHandle, row: &Row) -> Result<String, String> {
    let before = Records {
        revision: 0,
        entries: read(kernel)?,
    };
    projects::archive_take(&mut Store(kernel), &before, &row.id)
        .map_err(|e| e.diagnostic().to_string())?;
    Ok(row.label.clone())
}
pub fn read(kernel: &KernelHandle) -> Result<Vec<Value>, String> {
    match kernel.shell(ShellCall::Takes).wait() {
        Some(Ok(ShellReply::Recent(rows))) => Ok(rows.iter().map(kernel_value).collect()),
        Some(Err(e)) => Err(e.to_string()),
        _ => Err("The takes could not be read.".into()),
    }
}
/// The kernel's compare-and-replace of the `takes` store.
struct Store<'a>(&'a KernelHandle);
impl RecordHost for Store<'_> {
    fn replace_retaining(
        &mut self,
        _: &str,
        before: &Records,
        after: &[Value],
    ) -> pm_services::Result<u64> {
        let convert = |values: &[Value]| values.iter().filter_map(model_value).collect::<Vec<_>>();
        let failed = |why: &str| {
            pm_services::ServiceError::message(pm_services::ServiceErrorCode::Unavailable, why)
        };
        match self
            .0
            .shell(ShellCall::ReplaceTakes {
                expected: convert(&before.entries),
                next: convert(after),
            })
            .wait()
        {
            Some(Ok(ShellReply::Changed(true))) => Ok(before.revision + 1),
            Some(Ok(ShellReply::Changed(false))) => {
                Err(failed("The takes changed meanwhile. Try again."))
            }
            Some(Err(e)) => Err(failed(&e.to_string())),
            _ => Err(failed("The takes could not be saved.")),
        }
    }
}
/// Restore through the kernel: one Undo step, held to the document and
/// revision the person saw.
struct Restorer<'a> {
    kernel: &'a KernelHandle,
    /// The open document's own id.
    document: String,
    label: String,
}
impl TakeRestoreHost for Restorer<'_> {
    fn restore(
        &mut self,
        session: &Session,
        revision: u64,
        snapshot: &str,
    ) -> pm_services::Result<u64> {
        let failed = |why: String| {
            pm_services::ServiceError::message(pm_services::ServiceErrorCode::InvalidData, why)
        };
        let project = pm_model::json::parse(snapshot)
            .map_err(|_| failed("This take can't be read.".into()))?;
        if project.get("id").and_then(pm_model::Value::as_str) != Some(self.document.as_str()) {
            return Err(failed("This take belongs to another project.".into()));
        }
        let call = Call::Restore {
            project,
            label: self.label.clone(),
            expected_revision: revision,
            expected_document: session.incarnation,
        };
        match self
            .kernel
            .call(
                &session.project,
                pm_kernel::Request::new(pm_kernel::Caller::native(), call),
            )
            .wait()
        {
            Some(Ok(ack)) => match ack.reply {
                pm_kernel::Reply::Throw(e) => Err(failed(e.to_string())),
                _ => Ok(revision + 1),
            },
            Some(Err(e)) => Err(failed(e.to_string())),
            None => Err(failed("The project closed.".into())),
        }
    }
}

/// The host surface the Takes panel needs. The worker functions above are
/// already platform-neutral; these methods carry the panel's asynchronous
/// state, window feedback and context-menu seam.
pub(crate) trait TakesPanelController: Sized + 'static {
    fn takes_kernel(&self) -> KernelHandle;
    fn takes_published(&self) -> Option<Arc<Published>>;
    fn takes_tokens(&self) -> pm_design::Tokens;
    fn takes_state(&mut self) -> &mut State;
    fn takes_message(&mut self, message: String, cx: &mut Context<Self>);
    fn takes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    );

    /// Reads the takes on a worker; the panel shows them when they arrive.
    fn load_takes(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.takes_published().as_deref().and_then(document_id) else {
            return;
        };
        self.takes_state().loading = true;
        self.takes_state().project = Some(project.clone());
        let kernel = self.takes_kernel();
        let work = cx.background_spawn(async move {
            let all = read(&kernel)?;
            let rows = rows_for(&all, &project);
            Ok::<_, String>((all, rows))
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                v.takes_state().loading = false;
                match result {
                    Ok((all, rows)) => {
                        v.takes_state().all = Arc::new(all);
                        v.takes_state().rows = rows;
                    }
                    Err(e) => v.takes_state().status = e,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Save Take: the project as it stands, named `Take N` as v1 did.
    fn save_take_action(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.takes_published() else {
            return;
        };
        if self.takes_state().busy {
            return;
        }
        self.takes_state().busy = true;
        let kernel = self.takes_kernel();
        let work = cx.background_spawn(async move { save_default(&kernel, &p) });
        self.after_take_write(work, |label| format!("Saved {label}"), cx);
    }

    fn restore_take_action(&mut self, id: &str, cx: &mut Context<Self>) {
        let (Some(p), Some(row)) = (
            self.takes_published(),
            self.takes_state().rows.iter().find(|r| r.id == id).cloned(),
        ) else {
            return;
        };
        if self.takes_state().busy {
            return;
        }
        self.takes_state().busy = true;
        let kernel = self.takes_kernel();
        let all = self.takes_state().all.clone();
        let work = cx.background_spawn(async move { restore(&kernel, &p, &all, &row) });
        self.after_take_write(work, |label| format!("Restored {label}"), cx);
    }

    fn delete_take_action(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(row) = self.takes_state().rows.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        if self.takes_state().busy {
            return;
        }
        self.takes_state().busy = true;
        let kernel = self.takes_kernel();
        let work = cx.background_spawn(async move { delete(&kernel, &row) });
        self.after_take_write(work, |label| format!("Deleted {label}"), cx);
    }

    fn after_take_write(
        &mut self,
        work: Task<Result<String, String>>,
        done: impl FnOnce(String) -> String + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                v.takes_state().busy = false;
                let mut panel = std::mem::take(&mut v.takes_state().status);
                let mut window = String::new();
                take_write_feedback(&mut panel, &mut window, result, done);
                v.takes_state().status = panel;
                v.takes_message(window, cx);
                v.load_takes(cx);
                cx.notify();
            });
        })
        .detach();
    }
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
impl TakesPanelController for crate::session::Controller {
    fn takes_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn takes_published(&self) -> Option<Arc<Published>> {
        self.published.clone()
    }

    fn takes_tokens(&self) -> pm_design::Tokens {
        self.host.borrow().tokens.clone()
    }

    fn takes_state(&mut self) -> &mut State {
        &mut self.takes
    }

    fn takes_message(&mut self, message: String, _: &mut Context<Self>) {
        self.message = message;
    }

    fn takes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        _: &mut Context<Self>,
    ) {
        self.host.borrow().context_menu(entries, x, y);
    }
}

#[cfg(target_os = "macos")]
impl crate::session::Controller {
    /// Save Take: the project as it stands, named `Take N` as v1 did.
    pub fn save_take(&mut self, cx: &mut Context<Self>) {
        self.save_take_action(cx);
    }

    pub fn restore_take(&mut self, id: &str, cx: &mut Context<Self>) {
        self.restore_take_action(id, cx);
    }

    pub fn delete_take(&mut self, id: &str, cx: &mut Context<Self>) {
        self.delete_take_action(id, cx);
    }
}

use pm_kernel::locks::now_ms;
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:x}{:x}",
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed) ^ u64::from(std::process::id())
    )
}
/// Same-day takes read as a clock time, older ones as a short date (v1), in
/// the system's own formats; the tooltip gives both.
#[cfg(target_os = "macos")]
fn when(at: f64) -> (String, String) {
    use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle, NSString};
    let date = NSDate::dateWithTimeIntervalSince1970(at / 1000.);
    let formatter = NSDateFormatter::new();
    formatter.setDateFormat(Some(&NSString::from_str("yyyy-MM-dd")));
    let today = formatter.stringFromDate(&NSDate::now()).to_string();
    let same_day = formatter.stringFromDate(&date).to_string() == today;
    formatter.setLocalizedDateFormatFromTemplate(&NSString::from_str(if same_day {
        "jmm"
    } else {
        "MMMd"
    }));
    let short = formatter.stringFromDate(&date).to_string();
    formatter.setDateFormat(None);
    formatter.setDateStyle(NSDateFormatterStyle::MediumStyle);
    formatter.setTimeStyle(NSDateFormatterStyle::ShortStyle);
    (short, formatter.stringFromDate(&date).to_string())
}

#[cfg(target_os = "linux")]
fn when(at: f64) -> (String, String) {
    fn local_time(seconds: libc::time_t) -> libc::tm {
        unsafe {
            let mut out: libc::tm = std::mem::zeroed();
            libc::localtime_r(&seconds as *const _, &mut out);
            out
        }
    }

    fn format_time(format: &std::ffi::CStr, time: &libc::tm) -> String {
        unsafe {
            let mut buffer = [0 as libc::c_char; 128];
            let len = libc::strftime(
                buffer.as_mut_ptr(),
                buffer.len(),
                format.as_ptr(),
                time as *const _,
            );
            if len == 0 {
                return String::new();
            }
            std::ffi::CStr::from_ptr(buffer.as_ptr())
                .to_string_lossy()
                .into_owned()
        }
    }

    let seconds = (at / 1000.) as libc::time_t;
    let then = local_time(seconds);
    let now = local_time(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()) as libc::time_t,
    );
    let same_day =
        (then.tm_year, then.tm_mon, then.tm_mday) == (now.tm_year, now.tm_mon, now.tm_mday);
    let short_format = if same_day { c"%H:%M" } else { c"%b %d" };
    let short = format_time(short_format, &then);
    (short, format_time(c"%c", &then))
}

fn render<H: TakesPanelController>(
    v: &mut H,
    bounds: pm_shell::layout::Rect,
    cx: &mut Context<H>,
) -> AnyElement {
    let t = v.takes_tokens();
    let Some(project) = v.takes_published().as_deref().and_then(document_id) else {
        return pm_shell::kit::empty_state(
            &t,
            "square.stack.3d.up",
            "No Takes",
            "Open a project to save takes.",
        )
        .size_full()
        .justify_center()
        .p(px(t.metrics.inset))
        .into_any_element();
    };
    if v.takes_state().project.as_deref() != Some(project.as_str()) && !v.takes_state().loading {
        v.takes_state().rows.clear();
        v.takes_state().status.clear();
        v.load_takes(cx);
    }
    let (c, m, ty) = (&t.colors, &t.metrics, &t.typography);
    let height = (bounds.h - m.header).max(0.);
    let busy = v.takes_state().busy;
    let hover = c.hover;
    let save = div()
        .id("takes-save")
        .role(Role::Button)
        .aria_label("Save Take")
        .aria_disabled(busy)
        .flex_none()
        .h(px(m.control))
        .px(px(t.space.lg))
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .rounded(px(m.control_radius))
        .bg(rgb(if busy { c.fill } else { c.raised }))
        .border_1()
        .border_color(rgb(if busy { c.hairline } else { c.separator }))
        .when(!busy, |d| {
            d.cursor_pointer().hover_style(move |s| s.bg(rgb(hover)))
        })
        .when(busy, |d| d.opacity(0.55))
        .text_size(px(ty.label))
        .font_weight(FontWeight(ty.medium_weight))
        .text_color(rgb(if busy { c.muted } else { c.text }))
        .child("Save Take")
        .on_click(cx.listener(|v, _, _, cx| v.save_take_action(cx)));
    let mut body = div()
        .id("takes")
        .role(Role::List)
        .aria_label("Takes")
        .flex()
        .flex_col()
        .w_full()
        .h(px(height))
        .p(px(m.inset))
        .text_size(px(ty.body));
    if v.takes_state().rows.is_empty() && !v.takes_state().loading {
        body = body.child(
            pm_shell::kit::empty_state(
                &t,
                "square.stack.3d.up",
                "No Takes",
                "Save a take before exploring a new motion direction.",
            )
            .w_full()
            .flex_1()
            .justify_center()
            .child(save.mt(px(t.space.sm))),
        );
    } else {
        let mut list = div()
            .id("takes-rows")
            .flex()
            .flex_col()
            .gap(px(t.space.hair))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let rows = v.takes_state().rows.clone();
        for row in &rows {
            let (short, full) = when(row.at);
            let (restore, menu) = (row.id.clone(), row.id.clone());
            let tip = format!("{} · {full}", row.label);
            list = list.child(
                div()
                    .id(SharedString::from(format!("take-{}", row.id)))
                    .role(Role::Row)
                    .aria_label(format!("{}, {full}", row.label))
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(px(m.row))
                    .px(px(t.space.md))
                    .rounded(px(m.inner_radius))
                    .cursor_pointer()
                    .hover_style(move |s| s.bg(rgb(hover)))
                    .tooltip(pm_shell::view::tooltip(&t, tip))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(c.text))
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .pl(px(t.space.md))
                            .text_size(px(ty.minimum))
                            .font_features(pm_shell::kit::tabular())
                            .text_color(rgb(c.muted))
                            .child(short),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| v.restore_take_action(&restore, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                            let entries = [
                                pm_shell::MenuEntry::item("Restore", format!("takeRestore:{menu}")),
                                pm_shell::MenuEntry::item(
                                    "Delete Take",
                                    format!("takeDelete:{menu}"),
                                ),
                            ];
                            v.takes_context_menu(
                                &entries,
                                f32::from(e.position.x),
                                f32::from(e.position.y),
                                cx,
                            );
                        }),
                    ),
            );
        }
        body = body.child(list).child(
            div()
                .flex()
                .items_center()
                .gap(px(t.space.md))
                .pt(px(t.space.md))
                .child(save)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(ty.minimum))
                        .text_color(rgb(c.muted))
                        .child(v.takes_state().status.clone()),
                ),
        );
    }
    body.into_any_element()
}

fn take_write_feedback(
    panel: &mut String,
    window: &mut String,
    result: Result<String, String>,
    done: impl FnOnce(String) -> String,
) {
    let message = match result {
        Ok(label) => done(label),
        Err(error) => error,
    };
    *panel = message.clone();
    *window = message;
}
#[cfg(test)]
mod take_feedback_tests {
    use super::take_write_feedback;
    #[test]
    fn completed_take_writes_report_success_and_failure_in_the_window() {
        for (result, expected) in [
            (Ok("Opening shot".into()), "Saved Opening shot"),
            (Err("The disk is full".into()), "The disk is full"),
        ] {
            let (mut panel, mut window) = (String::new(), String::new());
            take_write_feedback(&mut panel, &mut window, result, |label| {
                format!("Saved {label}")
            });
            assert_eq!(window, expected);
            assert_eq!(panel, expected);
        }
    }
}
