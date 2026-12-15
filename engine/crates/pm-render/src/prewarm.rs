//! Background pipeline compilers owned by the renderer.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{Builder, JoinHandle};

/// Leaving a Vulkan call running at process shutdown can race driver unload.
/// Stop between builds, then wait for any calls already inside the driver.
#[derive(Default)]
pub(crate) struct Workers {
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

impl Workers {
    pub(crate) fn spawn(&mut self, name: String, task: impl FnOnce(&AtomicBool) + Send + 'static) {
        let stop = self.stop.clone();
        if let Ok(handle) = Builder::new().name(name).spawn(move || task(&stop)) {
            self.handles.push(handle);
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for worker in self.handles.drain(..) {
            let _ = worker.join();
        }
    }
}

pub(crate) type Compiler<T, R> = (JobQueue<T>, Mutex<mpsc::Receiver<R>>);

/// A worker queue whose pending jobs can move to the front without running
/// duplicate jobs. The channel wakes the worker once per submitted job.
pub(crate) struct JobQueue<T> {
    ready: mpsc::Sender<()>,
    jobs: Arc<Mutex<VecDeque<T>>>,
    // Drop the wake sender first so idle workers exit before the join.
    workers: Workers,
}

impl<T> JobQueue<T> {
    fn new() -> (Self, mpsc::Receiver<()>, Arc<Mutex<VecDeque<T>>>) {
        let (ready, wake) = mpsc::channel();
        let jobs = Arc::new(Mutex::new(VecDeque::new()));
        (
            Self {
                ready,
                jobs: jobs.clone(),
                workers: Workers::default(),
            },
            wake,
            jobs,
        )
    }

    pub(crate) fn start<R: Send + 'static>(
        name: &str,
        count: usize,
        compile: fn(T) -> R,
    ) -> Option<Compiler<T, R>>
    where
        T: Send + 'static,
    {
        let (mut jobs, wake, pending) = Self::new();
        let wake = Arc::new(Mutex::new(wake));
        let (tx, results) = mpsc::channel();
        for i in 0..count {
            let (wake, pending, tx) = (wake.clone(), pending.clone(), tx.clone());
            jobs.workers.spawn(format!("{name}-{i}"), move |stop| {
                pm_glsl::compiler::background_worker();
                while !stop.load(Ordering::Relaxed) {
                    let job = {
                        let wake = wake.lock().unwrap_or_else(|e| e.into_inner());
                        if wake.recv().is_err() {
                            break;
                        }
                        pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .pop_front()
                    };
                    // A frame can claim its own job after the wake was sent.
                    if let Some(job) = job
                        && tx.send(compile(job)).is_err()
                    {
                        break;
                    }
                }
            });
        }
        (!jobs.workers.handles.is_empty()).then_some((jobs, Mutex::new(results)))
    }

    pub fn send(&self, job: T) -> bool {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if self.ready.send(()).is_err() {
            return false;
        }
        jobs.push_back(job);
        true
    }

    pub fn remove(&self, matches: impl Fn(&T) -> bool) -> Option<T> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let index = jobs.iter().position(matches)?;
        jobs.remove(index)
    }

    fn clear(&self) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn promote(&self, matches: impl Fn(&T) -> bool) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = jobs.iter().position(matches) {
            let job = jobs.remove(index).expect("pending job");
            jobs.push_front(job);
        }
    }
}

impl<T> Drop for JobQueue<T> {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{JobQueue, Workers};
    use std::sync::{atomic::Ordering, mpsc};
    use std::time::Duration;

    #[test]
    fn retirement_cancels_and_joins_active_workers() {
        let mut workers = Workers::default();
        let (tx, rx) = mpsc::channel();
        for i in 0..2 {
            let tx = tx.clone();
            workers.spawn(format!("prewarm-{i}"), move |stop| {
                tx.send(false).unwrap();
                while !stop.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
                tx.send(true).unwrap();
            });
        }
        drop(tx);
        for _ in 0..2 {
            assert!(!rx.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        drop(workers);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [true, true]);
    }

    #[test]
    fn dropping_an_idle_compiler_releases_all_receivers() {
        let (jobs, result) = JobQueue::start("idle", 2, |n: u8| n + 1).unwrap();
        assert!(jobs.send(4));
        let result = result.into_inner().unwrap();
        assert_eq!(result.recv_timeout(Duration::from_secs(5)).unwrap(), 5);
        drop(jobs);
        assert_eq!(result.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn a_pending_cut_can_promote_and_reclaim_its_job() {
        let (queue, ready, pending) = JobQueue::new();
        for job in 0..4 {
            assert!(queue.send(job));
        }
        queue.promote(|job| *job == 3);
        queue.promote(|job| *job == 3);
        assert_eq!(queue.remove(|job| *job == 2), Some(2));
        for _ in 0..4 {
            ready.recv().unwrap();
        }
        assert_eq!(
            pending.lock().unwrap().drain(..).collect::<Vec<_>>(),
            [3, 0, 1]
        );
    }
}
