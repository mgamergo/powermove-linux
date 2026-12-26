//! Programs built ahead of their first frame (decision PROBE-1,
//! docs/engine/effects.md "Background probes and program builds").
//!
//! A definition's GPU program is built on first use: naga writes its MSL and
//! the Metal compiler runs on the thread that draws the frame. On a large
//! project's first play that put several hundred milliseconds of compiles
//! inside single frames. Today's compositor compiles its GL programs on
//! first use too, so its first play pays them as well; the engine moves the
//! work out of the frame instead. When a project opens or the definition
//! set changes (an extension installed, updated or reloaded), the renderer
//! queues the programs the document uses, then every other user program, to
//! one worker thread that builds them exactly as the frame would (the same
//! `Prepared::finish`, `GpuProgram::new` and pipeline for the working
//! format). A frame that reaches a program still being built waits for that
//! build, which started earlier than the frame would have; a frame that
//! reaches one never queued builds it in place, as before.
//!
//! Compiled programs persist across sessions where Metal keeps them: the
//! translation (steps 0 to 4) is in `pm_glsl::Cache` on disk, and Metal's
//! own shader cache keeps compiled functions per app bundle (wgpu exposes no
//! binary archive on Metal).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use pm_glsl::{Failure, Prepared};
use pm_protocol::common::DefinitionId;
use pm_protocol::definitions::DefinitionKind;

use super::program::GpuProgram;
use crate::prewarm::{Compiler, JobQueue};

pub(crate) type Key = (DefinitionKind, DefinitionId);

struct Job {
    key: Key,
    source: pm_glsl::Key,
    prepared: Arc<Prepared>,
    trusted: bool,
    device: wgpu::Device,
    format: wgpu::TextureFormat,
}

/// A program the worker built (or failed to build).
pub(crate) struct Built {
    pub key: Key,
    /// The source the build belongs to: a definition changed meanwhile
    /// drops it.
    pub source: pm_glsl::Key,
    pub result: Result<GpuProgram, Failure>,
    /// How long the build took on the worker (µs).
    pub us: u64,
}

/// The worker and the builds in flight.
#[derive(Default)]
pub(crate) struct Prewarm {
    worker: Option<Compiler<Job, Built>>,
    in_flight: HashMap<Key, pm_glsl::Key>,
    /// Builds finished off the frame thread, and their time (µs).
    pub built: u64,
    pub built_us: u64,
    /// Frames that waited for a build in flight, and how long (µs).
    pub waited: u64,
    pub waited_us: u64,
}

impl std::fmt::Debug for Prewarm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prewarm")
            .field("in_flight", &self.in_flight.len())
            .field("built", &self.built)
            .finish()
    }
}

/// Builds a program as its first frame would (the Metal compiler runs in
/// the pipeline).
pub(crate) fn build(
    device: &wgpu::Device,
    prepared: &Prepared,
    trusted: bool,
    label: &str,
    format: wgpu::TextureFormat,
) -> Result<GpuProgram, Failure> {
    let mut program = GpuProgram::from_prepared(device, prepared, label, trusted)?;
    program.pipeline(device, format)?;
    Ok(program)
}

impl Prewarm {
    /// Drops the background compiler thread once no jobs remain in flight,
    /// reclaiming its OS thread + TLS when idle. Re-spawns lazily if needed.
    pub fn shutdown_idle(&mut self) {
        if self.in_flight.is_empty() {
            self.worker = None;
        }
    }

    fn worker(&mut self) -> Option<&JobQueue<Job>> {
        if self.worker.is_none() {
            self.worker = JobQueue::start("pm-program-prewarm", 1, |job: Job| {
                let started = Instant::now();
                let result = pm_gpu::autoreleasepool(|| {
                    build(
                        &job.device,
                        &job.prepared,
                        job.trusted,
                        job.key.1.as_str(),
                        job.format,
                    )
                });
                Built {
                    key: job.key,
                    source: job.source,
                    result,
                    us: started.elapsed().as_micros() as u64,
                }
            });
        }
        self.worker.as_ref().map(|(jobs, _)| jobs)
    }

    /// Queues a build. False when it is already in flight or no worker runs.
    pub fn queue(
        &mut self,
        key: Key,
        source: pm_glsl::Key,
        prepared: Arc<Prepared>,
        trusted: bool,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> bool {
        if self.in_flight.get(&key) == Some(&source) {
            return false;
        }
        let Some(jobs) = self.worker() else {
            return false;
        };
        let sent = jobs.send(Job {
            key: key.clone(),
            source,
            prepared,
            trusted,
            device: device.clone(),
            format,
        });
        if sent {
            self.in_flight.insert(key, source);
        }
        sent
    }

    pub fn promote(&self, key: &Key, source: pm_glsl::Key) {
        if let Some((jobs, _)) = &self.worker {
            jobs.promote(|job| &job.key == key && job.source == source);
        }
    }

    pub fn in_flight(&self, key: &Key) -> bool {
        self.in_flight.contains_key(key)
    }

    /// Takes `key`'s build back if the worker has not started it (true: the
    /// caller builds it); false when it is being built or was never queued.
    pub fn reclaim(&mut self, key: &Key) -> bool {
        let Some(source) = self.in_flight.get(key).copied() else {
            return false;
        };
        if self.worker.as_ref().is_some_and(|(jobs, _)| {
            jobs.remove(|job| &job.key == key && job.source == source)
                .is_some()
        }) {
            self.in_flight.remove(key);
            return true;
        }
        false
    }

    /// The builds that finished, without waiting.
    pub fn take(&mut self) -> Vec<Built> {
        let mut out = Vec::new();
        if let Some((_, done)) = &self.worker {
            let done = done.lock().unwrap_or_else(|e| e.into_inner());
            while let Ok(built) = done.try_recv() {
                out.push(built);
            }
        }
        self.settle(&out);
        out
    }

    /// Waits for `key`'s build (and returns it with every other build that
    /// finished meanwhile). Returns what finished when the worker is gone.
    pub fn wait_for(&mut self, key: &Key) -> Vec<Built> {
        let started = Instant::now();
        let mut out = Vec::new();
        if let Some((_, done)) = &self.worker {
            let done = done.lock().unwrap_or_else(|e| e.into_inner());
            while self.in_flight.contains_key(key) {
                match done.recv() {
                    Ok(built) => {
                        if self.in_flight.get(&built.key) == Some(&built.source) {
                            self.in_flight.remove(&built.key);
                        }
                        out.push(built);
                    }
                    Err(_) => {
                        self.in_flight.clear();
                        break;
                    }
                }
            }
        }
        self.in_flight.remove(key);
        self.waited += 1;
        self.waited_us += started.elapsed().as_micros() as u64;
        self.settle(&out);
        out
    }

    fn settle(&mut self, built: &[Built]) {
        for b in built {
            if self.in_flight.get(&b.key) == Some(&b.source) {
                self.in_flight.remove(&b.key);
            }
        }
        self.built += built.len() as u64;
        self.built_us += built.iter().map(|b| b.us).sum::<u64>();
    }
}

/// The definitions a document's layers name: effects (`fx[].type`),
/// transitions (`transitionIn` and `transitionOut`) and extension layers
/// (`d.definition`), in the root composition and every `comps` entry, in
/// approximate timeline order without repeats. A hint for what to build first; what a
/// frame draws is decided by the plan.
pub(crate) fn document_definitions<'a>(
    layers: impl IntoIterator<Item = &'a pm_model::Node>,
    effects: &super::Effects,
) -> Vec<Key> {
    use pm_eval::node;
    let mut out = Vec::new();
    let mut saved = SavedEffects::default();
    for layer in layers {
        for fx in node::array(layer.get("fx")).unwrap_or_default() {
            if !matches!(
                fx.get("on").map(pm_model::Node::kind),
                Some(pm_model::NodeKind::Bool(false))
            ) {
                saved.push(effects, fx, &mut out);
            }
        }
        push_other_programs(layer, &mut out);
    }
    out
}

/// Resolve each authored revision once per scan. Program ids are also the
/// ids the foreground plan uses for legacy revisions and extension overrides.
#[derive(Default)]
pub(crate) struct SavedEffects<'a>(HashSet<(&'a str, Option<u64>)>);

impl<'a> SavedEffects<'a> {
    pub(crate) fn push(
        &mut self,
        effects: &super::Effects,
        fx: &'a pm_model::Node,
        out: &mut Vec<Key>,
    ) {
        use pm_eval::node;
        let Some(id) = node::string(fx.get("type")).and_then(|s| s.as_str()) else {
            return;
        };
        let version = fx.get("version");
        let number = if node::is_nullish(version) {
            None
        } else if let Some(n) = node::number(version) {
            Some(n.to_bits())
        } else {
            return;
        };
        if self.0.insert((id, number))
            && let Ok(key) = effects.saved_key(id, version)
        {
            push_program(out, DefinitionKind::Effect, &key);
        }
    }
}

pub(crate) fn push_other_programs(layer: &pm_model::Node, out: &mut Vec<Key>) {
    use pm_eval::node;
    let mut push = |kind, node| {
        if let Some(id) = node::string(node).and_then(|id| id.as_str()) {
            push_program(out, kind, id);
        }
    };
    for edge in ["transitionIn", "transitionOut"] {
        push(
            DefinitionKind::Transition,
            node::member(layer.get(edge), "type"),
        );
    }
    if node::is_str(layer.get("type"), "extension") {
        push(
            DefinitionKind::Layer,
            node::member(layer.get("d"), "definition"),
        );
    }
}

fn push_program(out: &mut Vec<Key>, kind: DefinitionKind, id: &str) {
    let key = (kind, DefinitionId::from(id));
    if !id.is_empty() && !out.contains(&key) {
        out.push(key);
    }
}
