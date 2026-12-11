//! Linux Background Tasks rows for render-cache fills.

use pm_engine_service::render_cache::DiskFrames;
use pm_promedia::tasks::{
    BackgroundTasks, ProgressUnit, TaskFailure, TaskFailureCode, TaskId, TaskKind, TaskSpec,
    TaskState,
};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn tasks() -> &'static Mutex<BackgroundTasks> {
    static TASKS: OnceLock<Mutex<BackgroundTasks>> = OnceLock::new();
    TASKS.get_or_init(|| Mutex::new(BackgroundTasks::default()))
}

pub(crate) fn snapshot() -> Vec<pm_promedia::tasks::Task> {
    tasks().lock().unwrap().all()
}

/// Cancellation for a freestanding tasks surface. The fill itself stops when
/// its follower notices the requested state; no render is killed from the UI thread.
pub(crate) fn cancel(id: u64) -> bool {
    tasks().lock().unwrap().cancel(TaskId(id)).is_ok()
}

/// Follow one render fill as a cancellable Background Tasks row.
pub(crate) fn follow(disk: DiskFrames, project: String, title: String, total: u64, fill_id: u64) {
    let ticket = {
        let mut tasks = tasks().lock().unwrap();
        tasks
            .enqueue(
                project.clone(),
                project,
                TaskSpec {
                    title,
                    kind: TaskKind::Render,
                    unit: ProgressUnit::Frames,
                    priority: 0,
                    total,
                },
            )
            .ok()
            .and_then(|id| tasks.start_next().filter(|ticket| ticket.id == id))
    };
    let Some(ticket) = ticket else { return };
    std::thread::Builder::new()
        .name("pm-render-task".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let state = tasks().lock().unwrap().worker_state(ticket);
                match state {
                    Ok(TaskState::CancelRequested | TaskState::PauseRequested) => {
                        disk.cancel_fill_serial(fill_id);
                        let _ = tasks().lock().unwrap().settle_control(ticket);
                        return;
                    }
                    Ok(TaskState::Running) => {}
                    _ => return,
                }
                let bars = disk.bars();
                if bars.fill != fill_id {
                    let _ = tasks().lock().unwrap().finish(
                        ticket,
                        Err(TaskFailure {
                            code: TaskFailureCode::Unknown,
                            diagnostic: "The render ended before its final state was observed"
                                .into(),
                        }),
                    );
                    return;
                }
                let mut tasks = tasks().lock().unwrap();
                let _ = tasks.progress(ticket, bars.done.min(total), total);
                if bars.running {
                    continue;
                }
                let result = match &bars.error {
                    None if bars.done >= total => Ok(()),
                    None => Err(TaskFailure {
                        code: TaskFailureCode::Unknown,
                        diagnostic: "The render stopped before every frame was rendered".into(),
                    }),
                    Some(error) => Err(TaskFailure {
                        code: if bars.disk_full {
                            TaskFailureCode::DiskFull
                        } else {
                            TaskFailureCode::Unknown
                        },
                        diagnostic: error.clone(),
                    }),
                };
                let _ = tasks.finish(ticket, result);
                return;
            }
        })
        .ok();
}

/// Test hook: render-task state is process-global like the export and
/// captions task stores, so tests clear it explicitly.
#[cfg(test)]
pub(crate) fn clear_for_tests() {
    *tasks().lock().unwrap() = BackgroundTasks::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_a_render_row_marks_it_terminal() {
        clear_for_tests();
        let id = tasks()
            .lock()
            .unwrap()
            .enqueue(
                "project".into(),
                "project".into(),
                TaskSpec {
                    title: "Render Selection".into(),
                    kind: TaskKind::Render,
                    unit: ProgressUnit::Frames,
                    priority: 0,
                    total: 12,
                },
            )
            .unwrap();
        let ticket = tasks().lock().unwrap().start_next().unwrap();
        assert_eq!(ticket.id, id);
        assert!(cancel(id.0));
        let task = tasks().lock().unwrap().get(id).unwrap().clone();
        assert_eq!(task.state, TaskState::CancelRequested);
        tasks().lock().unwrap().settle_control(ticket).unwrap();
        assert_eq!(
            tasks().lock().unwrap().get(id).unwrap().state,
            TaskState::Cancelled
        );
        assert!(!cancel(u64::MAX));
        clear_for_tests();
    }
}
