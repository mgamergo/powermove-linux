//! Integration tests and compile-time contracts for the shared desktop controller on Linux.

use gpui::{AnyElement, App, Window};
use pm_shell::{Command, integration::Integration, layout::Rect};
use std::{cell::RefCell, rc::Rc};

/// Portable desktop modules compiled into this internal closure. `runtime`
/// names the C09 engine contract evidence below rather than a product caller:
/// shared caller modules still join in their own chunks.
pub fn inventory() -> &'static [&'static str] {
    &[
        "access",
        "after_open",
        "agent_commands",
        "alert",
        "compile_agent_ops",
        "builtins",
        "cloud_media",
        "colour",
        "command_matrix",
        "composition_sheet",
        "entry",
        "export_coordinator",
        "extensions",
        "first_run",
        "frame_facts",
        "generated_panel",
        "ghost",
        "interpret_sheet",
        "lifecycle",
        "linked_sync",
        "media",
        "media_refresh",
        "pages",
        "panels",
        "play_range",
        "poster",
        "pro_media",
        "project_library",
        "raster_overrides",
        "render_frames",
        "rows",
        "runtime",
        "session",
        "shader_panel",
        "shuttle",
        "skimming",
        "store_window",
        "studio_panes",
        "surface_routes",
        "surfaces/documents",
        "svg_source",
        "telemetry",
        "timeline_surface",
        "viewer2",
        "workspaces",
    ]
}

/// Compile-time proof of the seam types in the real controller's Linux
/// closure. If a concrete macOS engine or viewer type returns to these
/// fields, this function stops compiling.
pub fn controller_runtime_is_seamed(controller: &crate::session::Controller) {
    use pm_engine_service::runtime::{EngineHost, ViewerRuntime};
    let _: &std::sync::Arc<dyn EngineHost> = &controller.engine;
    let _: &Option<std::sync::Arc<dyn ViewerRuntime>> = &controller.viewer;
}

/// Compile-time proof that extension state in this closure is an inert
/// resource snapshot, not the macOS compat host.
pub fn extensions_are_capability_gated(extensions: &crate::extensions::Extensions) {
    let _: &std::sync::Arc<pm_engine_service::resources::ResourceSnapshot> = &extensions.resources;
    assert!(!crate::extensions::hosting_available());
}

/// Compiler-resolved references to the Linux compile-closure modules. Unlike
/// the string inventory, this fails to compile when a listed module is absent
/// or falls out of the crate graph.
pub fn closure_module_references() -> usize {
    let media_objects: fn(&std::path::Path) -> std::path::PathBuf = crate::media::objects_dir;
    let format_facts: fn([f64; 2], f64) -> String = crate::panels::format_facts;
    let render_frames_install: fn(pm_engine_service::render_cache::DiskFrames) =
        crate::render_frames::install;
    media_objects as usize
        + format_facts as usize
        + render_frames_install as usize
        + std::mem::size_of::<crate::access::Access>()
        + std::mem::size_of::<crate::alert::Alert<bool>>()
        + std::mem::size_of::<crate::builtins::Host>()
        + std::mem::size_of::<crate::cloud_media::State>()
        + std::mem::size_of::<crate::colour::Scopes>()
        + std::mem::size_of::<crate::entry::Pending>()
        + std::mem::size_of::<crate::extensions::Extensions>()
        + std::mem::size_of::<crate::first_run::Flow>()
        + std::mem::size_of::<crate::generated_panel::WorkspaceJson>()
        + std::mem::size_of::<crate::lifecycle::Intent>()
        + std::mem::size_of::<crate::linked_sync::Sync>()
        + std::mem::size_of::<crate::media_refresh::Refresh>()
        + std::mem::size_of::<crate::pages::Pages>()
        + std::mem::size_of::<crate::poster::StillWatch>()
        + std::mem::size_of::<crate::pro_media::ProMedia>()
        + std::mem::size_of::<crate::project_library::ProjectLibrary>()
        + std::mem::size_of::<crate::raster_overrides::OverrideWindows>()
        + std::mem::size_of::<crate::shader_panel::State>()
        + std::mem::size_of::<crate::store_window::StoreWindow>()
        + std::mem::size_of::<crate::studio_panes::Pane>()
        + std::mem::size_of::<crate::surfaces::documents::Action>()
        + std::mem::size_of::<crate::svg_source::Watch>()
        + std::mem::size_of::<crate::telemetry::Opening>()
        + std::mem::size_of::<crate::viewer2::Popout>()
        + std::mem::size_of::<crate::workspaces::Cache>()
}

/// Non-test linkage proof for the real controller and its shell bridge. The
/// addresses keep their codegen units reachable in the feature-gated binary
/// without constructing a window or starting product behavior.
pub fn real_controller_linkage() -> bool {
    type Controller = crate::session::Controller;
    fn bridge_factory(entity: gpui::Entity<Controller>) -> Rc<dyn Integration> {
        Rc::new(crate::session::Bridge(entity))
    }
    let constructor: fn(
        pm_kernel::KernelHandle,
        std::sync::Arc<dyn pm_engine_service::runtime::EngineHost>,
        std::path::PathBuf,
        Option<std::path::PathBuf>,
        std::sync::Arc<crate::mcp::Host>,
        Option<pm_engine_service::linux_audio::Audio>,
        Rc<RefCell<pm_shell::Host>>,
        &mut gpui::Context<Controller>,
    ) -> Controller = Controller::new;
    let open: fn(
        &mut Controller,
        &str,
        pm_kernel::session::SessionSource,
        &mut gpui::Context<Controller>,
    ) -> Result<(), String> = Controller::compile_open;
    let save: fn(&mut Controller) -> Result<(), String> = Controller::compile_save;
    let close: fn(&mut Controller) -> Result<(), String> = Controller::compile_close;
    let bridge: fn(gpui::Entity<Controller>) -> Rc<dyn Integration> = bridge_factory;
    let workspace_panel = crate::workspaces::panel;
    let addresses = [
        constructor as usize,
        open as usize,
        save as usize,
        close as usize,
        bridge as usize,
        Controller::checked_commands as *const () as usize,
        Controller::unavailable_commands as *const () as usize,
        Controller::transport as *const () as usize,
        Controller::running as *const () as usize,
        Controller::seek as *const () as usize,
        Controller::apply_viewer_options as *const () as usize,
        Controller::rebuild_popout_viewer as *const () as usize,
        Controller::viewer_action as *const () as usize,
        Controller::request_close as *const () as usize,
        Controller::shell_window_id as *const () as usize,
        Controller::tick_builtins as *const () as usize,
        Controller::update_builtins as *const () as usize,
        Controller::drain_builtins as *const () as usize,
        Controller::step_zoom as *const () as usize,
        workspace_panel as *const () as usize,
    ];
    std::hint::black_box(addresses)
        .into_iter()
        .all(|address| address != 0)
}

/// The product-surface boundaries deliberately outside this compile prefix.
/// These are compile-closure inventory entries, not hidden omissions: each one
/// either waits for its own convergence chunk or is capability-gated off here.
pub fn remaining_prefix_boundaries() -> &'static [&'static str] {
    &[
        "extensions execution: capability-gated refusal; inert project records and consent metadata are preserved but extension install/execution remains a pending product decision outside this closure",
        "store installation and publishing are unavailable on Linux, browsing and search are read-only",
        "first-run skips Powermove account sign-in and directs provider and transcription setup to Settings",
    ]
}

/// Compile evidence that the neutral C09 runtime contract is inside this
/// closure without GPUI or a platform window object.
pub fn runtime_contract_compiled() -> bool {
    use pm_engine_service::runtime::{NullViewerSurface, ViewerCapabilities, ViewerSurfaceHandle};
    fn surface_handle<T: pm_engine_service::runtime::ViewerFrameSink + ?Sized>(surface: &T) {
        let _ = surface.as_any();
    }
    let surface: ViewerSurfaceHandle = std::sync::Arc::new(NullViewerSurface);
    surface_handle(&*surface);
    ViewerCapabilities::default() == ViewerCapabilities::default()
}

/// The narrow controller surface the compile shell uses. A real controller
/// implements named accessors/commands; this trait never exposes the legacy
/// Linux editor's mutable state.
pub trait CompileController {
    fn command(&mut self, name: &str, args: &[serde_json::Value]) -> bool;
    fn status(&self) -> String;
    fn drop_paths(&mut self, paths: &[std::path::PathBuf]);
}

/// Harness implementation of [`Integration`]. The shell boundary remains the
/// real one, so command-dispatch evidence transfers to the converged shell.
pub struct Harness<C: CompileController> {
    controller: Rc<RefCell<C>>,
}

impl<C: CompileController> Harness<C> {
    pub fn new(controller: Rc<RefCell<C>>) -> Self {
        Self { controller }
    }
}

impl<C: CompileController + 'static> Integration for Harness<C> {
    fn observe(&self, _: &mut gpui::Context<pm_shell::view::Editor>) {}

    fn command(&self, command: &Command, _: &mut Window, _: &mut App) -> bool {
        self.controller
            .borrow_mut()
            .command(&command.name, &command.args)
    }

    fn panel(&self, id: &str, bounds: Rect, _: &mut Window, _: &mut App) -> Option<AnyElement> {
        if id != "compile-shell" {
            return None;
        }
        let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        Some(crate::ghost::body(
            "compile-shell",
            bounds,
            None,
            None,
            &tokens,
        ))
    }

    fn project_id(&self, _: &App) -> Option<String> {
        Some("linux-compile-shell".into())
    }

    fn status(&self, _: &App) -> String {
        self.controller.borrow().status()
    }

    fn drop_paths(&self, paths: Vec<std::path::PathBuf>, _: &mut App) {
        self.controller.borrow_mut().drop_paths(&paths);
    }
}

/// A probe controller for tests and for the first harness milestone. It is
/// not a product controller; it records exactly what the seam delivered.
pub struct ProbeController {
    pub commands: Vec<String>,
    pub drops: Vec<std::path::PathBuf>,
    facts: crate::frame_facts::FrameFacts,
}

impl Default for ProbeController {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            drops: Vec::new(),
            facts: crate::frame_facts::FrameFacts::default(),
        }
    }
}

impl CompileController for ProbeController {
    fn command(&mut self, name: &str, _: &[serde_json::Value]) -> bool {
        if name != "compileShell.ping" {
            return false;
        }
        self.commands.push(name.into());
        true
    }

    fn status(&self) -> String {
        let playback = self
            .facts
            .playback_state(false, 0, std::time::Instant::now());
        format!(
            "compile shell · {} · rows inline ≤ {} · runtime {}",
            playback,
            crate::rows::INLINE_LAYERS,
            runtime_contract_compiled()
        )
    }

    fn drop_paths(&mut self, paths: &[std::path::PathBuf]) {
        self.drops.extend(paths.iter().cloned());
    }
}

pub fn probe() -> (Rc<dyn Integration>, Rc<RefCell<ProbeController>>) {
    let controller = Rc::new(RefCell::new(ProbeController::default()));
    (
        Rc::new(Harness::new(controller.clone())) as Rc<dyn Integration>,
        controller,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{EmptyView, TestAppContext, prelude::*};

    struct GeneratedPanelMount {
        integration: Rc<dyn Integration>,
        panel: String,
        bounds: Rect,
    }
    impl Render for GeneratedPanelMount {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.integration
                .panel(&self.panel, self.bounds, window, cx)
                .unwrap_or_else(|| gpui::div().into_any_element())
        }
    }

    #[test]
    fn inventory_names_the_real_controller_compile_closure() {
        let names = inventory();
        for required in [
            "session",
            "export_coordinator",
            "extensions",
            "pro_media",
            "viewer2",
            "workspaces",
            "surfaces/documents",
        ] {
            assert!(names.contains(&required), "missing {required}");
        }
        assert!(runtime_contract_compiled());
        assert!(closure_module_references() != 0);
        assert!(real_controller_linkage());
        for closed in ["session macOS product impl", "builtins panel views"] {
            assert!(
                !remaining_prefix_boundaries()
                    .iter()
                    .any(|entry| entry.contains(closed)),
                "closed boundary still listed: {closed}"
            );
        }
        assert!(
            remaining_prefix_boundaries()
                .iter()
                .any(|entry| entry.contains("extensions execution"))
        );
        let main = include_str!("main.rs");
        for name in names.iter().copied().filter(|name| !name.contains('/')) {
            if matches!(name, "runtime") {
                continue;
            }
            let declaration = format!("mod {name};");
            assert!(
                main.lines().any(|line| line.trim() == declaration),
                "inventory entry {name} is not a crate module"
            );
        }
    }

    #[test]
    fn inventory_sources_have_no_macos_hosting_types() {
        fn sources(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, files);
                } else if path.extension() == Some(std::ffi::OsStr::new("rs")) {
                    files.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/linux_compile");
        let mut files = Vec::new();
        sources(&root, &mut files);
        files.sort();
        assert!(files.len() >= 20, "inventory should scan every shim source");
        for source in files.iter().map(|path| {
            std::fs::read_to_string(path).unwrap_or_else(|err| panic!("{path:?}: {err}"))
        }) {
            for forbidden in [
                "objc2",
                "MainThreadMarker",
                "MacDomHost",
                "pm_compat_runner",
                "gpui_macos",
                "objc2_app_kit",
            ] {
                assert!(
                    !source.contains(forbidden),
                    "macOS-only type reference: {forbidden}"
                );
            }
        }
        let target = match std::env::consts::ARCH {
            "x86_64" => "x86_64-unknown-linux-gnu",
            "aarch64" => "aarch64-unknown-linux-gnu",
            arch => panic!("unsupported Linux test architecture: {arch}"),
        };
        let tree = std::process::Command::new(env!("CARGO"))
            .args([
                "tree",
                "--locked",
                "--target",
                target,
                "--features",
                "linux-compile-shell",
                "--edges",
                "normal",
                "-p",
                "pm-native-app",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(
            tree.status.success(),
            "cargo tree failed: {}",
            String::from_utf8_lossy(&tree.stderr)
        );
        let tree = String::from_utf8(tree.stdout).unwrap();
        for forbidden in [
            "objc2",
            "gpui_ce_macos",
            "gpui-macos",
            "gpui_macos",
            "pm-compat-runner",
            "pm_compat_runner",
        ] {
            assert!(
                !tree.contains(forbidden),
                "macOS hosting crate in the Linux dependency graph: {forbidden}"
            );
        }
        let session = include_str!("session.rs");
        assert!(session.contains("Arc<dyn EngineHost>"));
        assert!(session.contains("Arc<dyn ViewerRuntime>"));
        assert!(session.contains("#[cfg(target_os = \"macos\")]"));
    }

    #[derive(Default)]
    struct CompileEngine {
        next_viewer: std::sync::atomic::AtomicU64,
        viewers: std::sync::Mutex<Vec<std::sync::Weak<CompileViewer>>>,
        render_cache: pm_engine_service::render_cache::DiskFrames,
    }

    struct CompileViewer {
        id: pm_engine_service::runtime::ViewerId,
        status: std::sync::Mutex<pm_engine_service::runtime::ViewerStatus>,
        commands: std::sync::Mutex<Vec<pm_protocol::clock::TransportCommand>>,
        media_publications: std::sync::atomic::AtomicUsize,
        media_mode: std::sync::Mutex<pm_engine_service::MediaMode>,
        retired: std::sync::atomic::AtomicBool,
    }

    impl CompileViewer {
        fn new(id: pm_engine_service::runtime::ViewerId) -> Self {
            Self {
                id,
                status: Default::default(),
                commands: Default::default(),
                media_publications: 0.into(),
                media_mode: Default::default(),
                retired: false.into(),
            }
        }
    }

    impl pm_engine_service::runtime::ViewerRuntime for CompileViewer {
        fn id(&self) -> pm_engine_service::runtime::ViewerId {
            self.id
        }

        fn retire(&self) -> anyhow::Result<()> {
            self.retired
                .store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        }

        fn publish(&self, _published: &pm_kernel::Published) -> anyhow::Result<()> {
            Ok(())
        }

        fn snapshot(&self, _snapshot: pm_engine_service::Snapshot) -> anyhow::Result<()> {
            Ok(())
        }

        fn media(&self, _media: pm_engine_service::MediaCatalog) -> anyhow::Result<()> {
            self.media_publications
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(())
        }

        fn media_mode(&self, mode: pm_engine_service::MediaMode) -> anyhow::Result<()> {
            *self.media_mode.lock().unwrap() = mode;
            Ok(())
        }

        fn command(&self, command: pm_protocol::clock::TransportCommand) -> anyhow::Result<()> {
            self.commands.lock().unwrap().push(command);
            let mut status = self.status.lock().unwrap();
            status.command_sequence += 1;
            status.applied_sequence = status.command_sequence;
            match command {
                pm_protocol::clock::TransportCommand::Play { rate } => {
                    status.rate = rate;
                    status.playing = true;
                    status.starting = false;
                }
                pm_protocol::clock::TransportCommand::Pause => {
                    status.rate = pm_protocol::common::PlaybackRate::STOPPED;
                    status.playing = false;
                    status.starting = false;
                }
                pm_protocol::clock::TransportCommand::Seek { time, .. } => {
                    status.time = time;
                }
                _ => {}
            }
            Ok(())
        }

        fn skim(
            &self,
            _time: Option<pm_protocol::common::Ticks>,
            _input: f64,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn scrub(&self, time: pm_protocol::common::Ticks) -> anyhow::Result<()> {
            let mut status = self.status.lock().unwrap();
            status.playing = false;
            status.rate = pm_protocol::common::PlaybackRate::STOPPED;
            status.time = time;
            Ok(())
        }

        fn quality(&self, quality: pm_engine_service::policy::Quality) -> anyhow::Result<()> {
            self.status.lock().unwrap().effective_quality = match quality {
                pm_engine_service::policy::Quality::Full
                | pm_engine_service::policy::Quality::Auto => 1.,
                pm_engine_service::policy::Quality::Half => 0.5,
                pm_engine_service::policy::Quality::Quarter => 0.25,
            };
            Ok(())
        }

        fn set_shown(&self, _shown: bool) -> anyhow::Result<()> {
            Ok(())
        }

        fn overlays(
            &self,
            _stamp: pm_engine_service::policy::Stamp,
            _time: pm_protocol::common::Ticks,
            _geometry: pm_engine_service::OverlayGeometry,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn status(&self) -> pm_engine_service::runtime::ViewerStatus {
            self.status.lock().unwrap().clone()
        }

        fn capabilities(&self) -> pm_engine_service::runtime::ViewerCapabilities {
            pm_engine_service::runtime::ViewerCapabilities {
                caller_driven_frames: true,
                ..Default::default()
            }
        }
    }

    impl CompileEngine {
        fn open_viewer(
            &self,
        ) -> (
            pm_engine_service::runtime::ViewerId,
            std::sync::Arc<dyn pm_engine_service::runtime::ViewerRuntime>,
        ) {
            let id = pm_engine_service::runtime::ViewerId(
                self.next_viewer
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1,
            );
            let viewer = std::sync::Arc::new(CompileViewer::new(id));
            self.viewers
                .lock()
                .unwrap()
                .push(std::sync::Arc::downgrade(&viewer));
            (id, viewer)
        }

        fn media_publications(&self) -> usize {
            self.viewers
                .lock()
                .unwrap()
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .map(|viewer| {
                    viewer
                        .media_publications
                        .load(std::sync::atomic::Ordering::Acquire)
                })
                .sum()
        }
    }

    impl pm_engine_service::runtime::EngineHost for CompileEngine {
        fn notifications(&self) -> async_channel::Receiver<()> {
            let (_sender, receiver) = async_channel::unbounded();
            receiver
        }

        fn open_viewer_fed(
            &self,
            _request: pm_engine_service::runtime::ViewerRequest,
            _feed: pm_engine_service::resources::ResourceFeed,
        ) -> anyhow::Result<(
            pm_engine_service::runtime::ViewerId,
            std::sync::Arc<dyn pm_engine_service::runtime::ViewerRuntime>,
        )> {
            Ok(self.open_viewer())
        }

        fn replace_viewer_fed(
            &self,
            _old: pm_engine_service::runtime::ViewerId,
            _request: pm_engine_service::runtime::ViewerRequest,
            _feed: pm_engine_service::resources::ResourceFeed,
        ) -> anyhow::Result<(
            pm_engine_service::runtime::ViewerId,
            std::sync::Arc<dyn pm_engine_service::runtime::ViewerRuntime>,
        )> {
            Ok(self.open_viewer())
        }

        fn memory_usage(&self) -> pm_engine_service::memory::CacheUsage {
            Default::default()
        }

        fn export_activity(&self) -> pm_engine_service::runtime::ExportActivity {
            Default::default()
        }

        fn render_cache(&self) -> pm_engine_service::render_cache::DiskFrames {
            self.render_cache.clone()
        }
    }

    struct RealControllerFixture {
        entity: gpui::Entity<crate::session::Controller>,
        integration: Rc<dyn Integration>,
        window: gpui::WindowHandle<pm_shell::view::Editor>,
        kernel: pm_kernel::KernelHandle,
        engine: std::sync::Arc<CompileEngine>,
        profile: std::path::PathBuf,
        _actor: pm_kernel::KernelActor,
        _temp: tempfile::TempDir,
    }

    fn write_fixture_project(
        path: &std::path::Path,
        extensions: Option<(pm_model::Value, pm_model::Value)>,
    ) {
        let document = pm_model::json::parse(include_str!(
            "../../kernel/src/project_io/fixtures/main-document.json"
        ))
        .unwrap()
        .get("proj")
        .unwrap()
        .clone();
        save_fixture_document(path, document, extensions);
    }

    fn save_fixture_document(
        path: &std::path::Path,
        document: pm_model::Value,
        extensions: Option<(pm_model::Value, pm_model::Value)>,
    ) {
        use pm_kernel::project_io::{SaveOptions, SaveTarget};
        let mut store = pm_kernel::DocumentStore::new_untitled(document);
        let mut plan = store
            .prepare_save(
                SaveTarget::SaveAs {
                    path: path.to_path_buf(),
                    replace: true,
                },
                SaveOptions::default(),
            )
            .unwrap();
        if let Some((manifest, files)) = extensions {
            plan.set_export_extension_bundle(Some(manifest), Some(files));
        }
        store.finish_save(plan.run().unwrap()).unwrap();
    }

    fn write_fixture_project_with_source_path(path: &std::path::Path, source: &std::path::Path) {
        use pm_kernel::project_io::{SaveOptions, SaveTarget};
        let source_json = serde_json::to_string(source.to_str().unwrap()).unwrap();
        let document = pm_model::json::parse(
            &include_str!("../../kernel/src/project_io/fixtures/main-document.json").replacen(
                "\"/synthetic/offline.mov\"",
                &source_json,
                1,
            ),
        )
        .unwrap()
        .get("proj")
        .unwrap()
        .clone();
        let mut store = pm_kernel::DocumentStore::new_untitled(document);
        let plan = store
            .prepare_save(
                SaveTarget::SaveAs {
                    path: path.to_path_buf(),
                    replace: true,
                },
                SaveOptions::default(),
            )
            .unwrap();
        store.finish_save(plan.run().unwrap()).unwrap();
    }

    /// A library Media Store key whose bytes are the external source path.
    /// Kernel open hydrates the matching asset's media entry from this record.
    fn write_media_store_record(profile: &std::path::Path, key: &str, source: &std::path::Path) {
        use sha2::Digest;
        let bytes = std::fs::read(source).unwrap();
        let hash = format!("{:x}", sha2::Sha256::digest(&bytes));
        let store = profile.join("Media Store");
        std::fs::create_dir_all(store.join("keys")).unwrap();
        let name = format!("{:x}.json", sha2::Sha256::digest(key.as_bytes()));
        let record = serde_json::json!({
            "key": key,
            "hash": hash,
            "size": bytes.len(),
            "type": "video/quicktime",
            "revision": "source-r1",
            "path": source,
            "at": 1,
            "source": "indexeddb"
        });
        std::fs::write(store.join("keys").join(name), record.to_string()).unwrap();
    }

    fn settle_kernel_events(fixture: &RealControllerFixture, cx: &mut TestAppContext) {
        fixture.kernel.sync().wait().unwrap();
        for _ in 0..3 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(25));
            cx.run_until_parked();
        }
    }

    fn real_controller_fixture(cx: &mut TestAppContext) -> RealControllerFixture {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let config = pm_kernel::KernelConfig {
            journal_root: Some(profile.join("journals")),
            backup_root: Some(profile.join("backups")),
            lock_root: Some(profile.join("locks")),
            ..Default::default()
        };
        let actor = pm_kernel::KernelActor::spawn(config);
        let kernel = actor.handle();
        assert!(matches!(
            kernel
                .shell(pm_kernel::session::ShellCall::AttachLibrary {
                    profile: profile.clone(),
                    format: pm_kernel::persistence::DiskFormat::V1_3,
                    electron_profile: None,
                })
                .wait(),
            Some(Ok(pm_kernel::session::ShellReply::Library(
                pm_kernel::locks::OpenDecision::Writable
            )))
        ));
        let mcp = pm_mcp::app_host::Host::new(kernel.clone(), profile.clone());
        let engine = std::sync::Arc::new(CompileEngine::default());
        let entity_slot = Rc::new(RefCell::new(None));
        let integration_slot = Rc::new(RefCell::new(None));
        let window = cx.update(|cx| {
            let entity_slot = entity_slot.clone();
            let integration_slot = integration_slot.clone();
            let kernel = kernel.clone();
            let profile = profile.clone();
            let engine = engine.clone();
            pm_shell::linux::open_integrated(
                gpui::WindowOptions::default(),
                move |host, window, cx| {
                    crate::entry::install_close_guard(host.clone(), window, cx);
                    let entity = cx.new(|cx| {
                        crate::session::Controller::new(
                            kernel.clone(),
                            engine.clone(),
                            profile.clone(),
                            None,
                            mcp.clone(),
                            None,
                            host,
                            cx,
                        )
                    });
                    *entity_slot.borrow_mut() = Some(entity.clone());
                    let bridge = Rc::new(crate::session::Bridge(entity)) as Rc<dyn Integration>;
                    *integration_slot.borrow_mut() = Some(bridge.clone());
                    bridge
                },
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let entity = entity_slot.borrow().as_ref().unwrap().clone();
            let window: gpui::AnyWindowHandle = window.into();
            crate::entry::register(&entity, window, cx);
            crate::alert::register_host(
                window.window_id().as_u64(),
                entity.entity_id().as_u64(),
                entity.read(cx).compile_alert_host.clone(),
            );
        });
        RealControllerFixture {
            entity: entity_slot.borrow().clone().unwrap(),
            integration: integration_slot.borrow().clone().unwrap(),
            window,
            kernel,
            engine,
            profile,
            _actor: actor,
            _temp: temp,
        }
    }

    #[gpui::test]
    fn the_real_controller_dispatches_an_integration_command(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let integration = fixture.integration.clone();
        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "compileShell.ping".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        let message = cx.update(|cx| fixture.entity.read(cx).message.clone());
        assert_eq!(message, "compile shell ping");
        cx.update(|cx| controller_runtime_is_seamed(fixture.entity.read(cx)));
        cx.update(|cx| extensions_are_capability_gated(&fixture.entity.read(cx).extensions));
    }

    #[gpui::test]
    fn the_store_page_browses_and_searches_read_only_metadata(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let integration = fixture.integration.clone();
        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "store".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_eq!(controller.pages.shown.as_deref(), Some("store"));
            assert!(controller.store.is_some());
        });
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.update(|cx| {
            let store = fixture.entity.read(cx).store.clone().unwrap();
            assert_eq!(store.read(cx).names(), ["Featured"]);
            store.update(cx, |store, cx| {
                store.submit("Glow & light".into(), Some("effects"), cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let store = fixture.entity.read(cx).store.clone().unwrap();
            assert_eq!(store.read(cx).names(), ["Glow"]);
            assert!(crate::store_window::READ_ONLY.contains("Installing, running and publishing"));
        });
        let closed = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "store".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(closed);
        fixture.window.update(cx, |_, _, cx| cx.notify()).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.run_until_parked();
        cx.update(|cx| assert!(fixture.entity.read(cx).store.is_none()));
    }

    #[gpui::test]
    fn home_navigation_leaves_a_visible_page_before_toggling_home(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-home-page-navigation");
        assert!(send_integration(&fixture, cx, "projects", vec![]));
        assert!(send_integration(&fixture, cx, "store", vec![]));
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.home_shown());
            assert_eq!(controller.pages.shown.as_deref(), Some("store"));
        });

        assert!(send_integration(&fixture, cx, "leaveHome", vec![]));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(!controller.home_shown());
            assert_eq!(controller.pages.shown, None);
        });

        assert!(send_integration(&fixture, cx, "projects", vec![]));
        assert!(send_integration(&fixture, cx, "store", vec![]));
        assert!(send_integration(&fixture, cx, "projects", vec![]));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(
                !controller.home_shown(),
                "Projects kept its ordinary toggle after leaving Store"
            );
            assert_eq!(controller.pages.shown, None);
        });
    }

    #[gpui::test]
    fn project_library_presents_and_opens_through_the_controller(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("library-open-fixture.pmv");
        write_fixture_project(&path, None);
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        let present_home = |fixture: &RealControllerFixture, cx: &mut TestAppContext| {
            fixture.entity.update(cx, |controller, cx| {
                controller.sync_home_visibility(cx);
            });
        };
        present_home(&fixture, cx);
        visual.simulate_frame();
        cx.run_until_parked();
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-library-open",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
            controller.compile_save().unwrap();
        });
        present_home(&fixture, cx);
        visual.simulate_frame();
        cx.run_until_parked();
        fixture
            .entity
            .update(cx, |controller, _| controller.compile_close().unwrap());

        present_home(&fixture, cx);
        visual.simulate_frame();
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.home_shown());
            assert!(controller.home_visible);
            assert!(controller.library.is_some());
        });

        let mut row = None;
        for _ in 0..250 {
            visual.simulate_frame();
            cx.run_until_parked();
            row = cx.update(|cx| {
                fixture.entity.read(cx).library.clone().and_then(|library| {
                    library
                        .read(cx)
                        .library_controller()
                        .rows
                        .iter()
                        .find(|row| row.id == "compile-shell-library-open" && !row.trashed)
                        .cloned()
                })
            });
            if row.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        let row = row.expect("the library worker never published the fixture row");
        let library = cx.update(|cx| fixture.entity.read(cx).library.clone().unwrap());
        library.update(cx, |home, cx| {
            home.library_controller_mut()
                .double_click(&row.id, false)
                .unwrap();
            home.pump(cx);
        });
        drop(library);

        let mut opened = false;
        for _ in 0..250 {
            visual.simulate_frame();
            cx.run_until_parked();
            opened = cx.update(|cx| {
                fixture
                    .entity
                    .read(cx)
                    .session
                    .as_ref()
                    .is_some_and(|session| session.project == row.id)
            });
            if opened {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        assert!(opened, "opening from Home never reached the controller");
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(!controller.home_shown());
            assert!(controller.published.is_some());
        });
        fixture.entity.update(cx, |controller, _| {
            controller.library = None;
        });
        fixture.window.update(cx, |_, _, cx| cx.notify()).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_generated_panel_mounts_and_follows_workspace_publications(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-generated-panel");
        let panel_id = "exposure-controls";
        let write_custom =
            |fixture: &RealControllerFixture, cx: &mut TestAppContext, label: &str| {
                let mut usable = false;
                for _ in 0..250 {
                    cx.run_until_parked();
                    usable = cx.update(|cx| {
                        fixture
                            .entity
                            .read(cx)
                            .workspace_store()
                            .project
                            .as_ref()
                            .is_some_and(pm_shell::workspace::usable)
                    });
                    if usable {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    cx.executor()
                        .advance_clock(std::time::Duration::from_millis(20));
                }
                assert!(usable, "the shell never seeded the project workspace");
                let before = cx.update(|cx| {
                    fixture
                        .entity
                        .read(cx)
                        .workspace_store()
                        .project
                        .clone()
                        .expect("fixture project workspace")
                });
                let mut after = before.clone();
                after["custom"] = serde_json::json!([{
                    "id": panel_id,
                    "title": "Exposure",
                    "controls": [{
                        "type": "slider",
                        "label": label,
                        "stateKey": "exposure",
                        "def": 0.5,
                        "min": 0,
                        "max": 1
                    }]
                }]);
                cx.update(|cx| {
                    fixture
                        .entity
                        .read(cx)
                        .write_workspace(pm_shell::workspace::Write::Active { before, after });
                });
                let mut written = false;
                for _ in 0..250 {
                    settle_kernel_events(fixture, cx);
                    written = cx.update(|cx| {
                        fixture
                            .entity
                            .read(cx)
                            .workspace_store()
                            .project
                            .as_ref()
                            .and_then(|project| project.pointer("/custom/0/controls/0/label"))
                            .and_then(serde_json::Value::as_str)
                            == Some(label)
                    });
                    if written {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                assert!(written, "the workspace write never published");
            };

        write_custom(&fixture, cx, "Exposure");
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            let project = controller.workspace_store().project.clone().unwrap();
            assert_eq!(project["custom"][0]["id"], panel_id);
            assert!(
                controller.panel_builds.contains_key(panel_id),
                "the workspace publication did not reach generated panel state"
            );
        });

        let integration = fixture.integration.clone();
        let bounds = pm_shell::layout::Rect {
            x: 0.,
            y: 0.,
            w: 320.,
            h: 240.,
        };
        let mount_view = cx.new(|_| GeneratedPanelMount {
            integration: integration.clone(),
            panel: panel_id.into(),
            bounds,
        });
        let mut mounting = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        let mounted = mounting.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(bounds.w), gpui::px(bounds.h)),
            |_, _| mount_view.clone().into_any_element(),
        );
        cx.update(|cx| {
            assert!(
                fixture
                    .entity
                    .read(cx)
                    .panel_build_views
                    .contains_key(panel_id),
                "the mounted panel did not create its build view"
            );
        });

        write_custom(&fixture, cx, "Exposure amount");
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            let state = controller.panel_builds.get(panel_id).unwrap();
            assert!(
                state.pending.iter().any(|row| *row == 0),
                "the changed control publication did not reach the mounted panel"
            );
        });
        let _ = mounted;
        drop(mount_view);
        fixture.entity.update(cx, |controller, _| {
            controller.panel_build_views.clear();
            controller.panel_builds.clear();
        });
        fixture.window.update(cx, |_, _, cx| cx.notify()).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.run_until_parked();
    }

    #[gpui::test]
    fn generated_pick_commands_reach_the_shared_select_picker(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-generated-pick");
        let panel_id = "quality-controls";
        let mut usable = false;
        for _ in 0..250 {
            cx.run_until_parked();
            usable = cx.update(|cx| {
                fixture
                    .entity
                    .read(cx)
                    .workspace_store()
                    .project
                    .as_ref()
                    .is_some_and(pm_shell::workspace::usable)
            });
            if usable {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        assert!(usable, "the shell never seeded the project workspace");
        let before = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .workspace_store()
                .project
                .clone()
                .expect("fixture project workspace")
        });
        let mut after = before.clone();
        after["custom"] = serde_json::json!([{
            "id": panel_id,
            "title": "Quality",
            "controls": [{
                "type": "select",
                "label": "Quality",
                "stateKey": "quality",
                "def": "draft",
                "options": ["draft", "final"]
            }]
        }]);
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .write_workspace(pm_shell::workspace::Write::Active { before, after });
        });
        settle_kernel_events(&fixture, cx);

        assert!(send_integration(
            &fixture,
            cx,
            "generatedPick:1:0:quality-controls",
            vec![]
        ));
        let mut picked = false;
        for _ in 0..250 {
            settle_kernel_events(&fixture, cx);
            picked = cx.update(|cx| {
                fixture
                    .entity
                    .read(cx)
                    .workspace_store()
                    .project
                    .as_ref()
                    .and_then(|project| project.pointer("/custom/0/state/quality"))
                    .and_then(serde_json::Value::as_str)
                    == Some("final")
            });
            if picked {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            picked,
            "the generated select command never wrote its picked option"
        );
    }

    #[gpui::test]
    fn first_run_presents_the_shared_welcome_and_completes_non_account_steps(
        cx: &mut TestAppContext,
    ) {
        let fixture = real_controller_fixture(cx);
        let profile = fixture.profile.clone();
        let flow = std::rc::Rc::new(std::cell::RefCell::new(crate::first_run::Flow::new(
            profile.clone(),
            true,
        )));
        let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let window = cx
            .update(|cx| crate::first_run::open(flow.clone(), tokens, fixture.kernel.clone(), cx))
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert!(window.entity(cx).is_ok()));
        for key in [
            "enter", "right", "enter", "enter", "enter", "enter", "enter",
        ] {
            cx.simulate_keystrokes(window.into(), key);
        }
        cx.run_until_parked();
        assert_eq!(
            flow.borrow().onboarding.step,
            pm_services::surface_backing::onboarding::Step::Complete
        );
        assert!(pm_first_launch::onboarding_completed(&profile));
        cx.update(|cx| {
            assert!(window.entity(cx).is_err());
            assert!(fixture.window.entity(cx).is_ok());
        });
        let marker = std::fs::read(profile.join(pm_first_launch::ONBOARDING_MARKER)).unwrap();
        let marker: serde_json::Value = serde_json::from_slice(&marker).unwrap();
        assert_eq!(marker["timelineMode"], "tracks");
        assert!(send_integration(&fixture, cx, "newProject", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "setup timeline preference was lost",
            |controller| {
                controller.published.as_ref().is_some_and(|p| {
                    p.ui_state
                        .timeline
                        .get("mode")
                        .and_then(pm_model::Value::as_str)
                        == Some("tracks")
                })
            },
        );
    }

    #[gpui::test]
    fn media_refresh_notices_a_modified_source_file(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let source = fixture.profile.join("source.mov");
        std::fs::write(&source, [1u8; 9]).unwrap();
        write_media_store_record(&fixture.profile, "media:synthetic", &source);
        let path = fixture.profile.join("media-refresh-fixture.pmv");
        write_fixture_project_with_source_path(&path, &source);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-media-refresh",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        fixture.entity.update(cx, |controller, cx| {
            controller.refresh_compile_publication();
            controller.refresh_media(cx);
        });

        let mut resolved = false;
        for _ in 0..100 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            resolved = cx.update(|cx| {
                let controller = fixture.entity.read(cx);
                controller.media_resolved
                    && controller.media.originals.get("linked") == Some(&source)
            });
            if resolved {
                break;
            }
        }
        assert!(
            resolved,
            "the initial media resolution never adopted the source"
        );
        let before = cx.update(|cx| fixture.entity.read(cx).media_refresh.observation_epoch());
        let media_before = fixture.engine.media_publications();

        let watch = pm_engine_service::sequence_watch::global();
        let mut watched = false;
        for _ in 0..100 {
            watch.rescan();
            watched = watch.snapshot().generations.contains_key(&source);
            if watched {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(watched, "the media source never entered the watch snapshot");

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&source, [2u8; 9]).unwrap();
        let mut refreshed = false;
        for _ in 0..250 {
            watch.rescan();
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            refreshed = cx.update(|cx| {
                let controller = fixture.entity.read(cx);
                controller.media_resolved
                    && controller.media_refresh.observation_epoch() > before
                    && controller.media.originals.get("linked") == Some(&source)
                    && fixture.engine.media_publications() > media_before
            });
            if refreshed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            refreshed,
            "the modified source file did not refresh and republish through the controller"
        );

        let stop = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .media_refresh
                .watch_stop_for_test()
                .expect("media watch is running")
        });
        fixture.entity.update(cx, |controller, _| {
            controller.compile_close().unwrap();
        });
        assert!(
            stop.load(std::sync::atomic::Ordering::Acquire),
            "closing the session did not stop its media polling task"
        );
        let mut untracked = false;
        for _ in 0..100 {
            watch.rescan();
            untracked = !watch.snapshot().generations.contains_key(&source);
            if untracked {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            untracked,
            "closing the session left its media source registered"
        );
    }

    #[gpui::test]
    fn bridge_undo_and_redo_reach_the_kernel_and_republication(cx: &mut TestAppContext) {
        use pm_kernel::{Call, Caller, CompCommand, Request};
        fn published_width(published: &pm_kernel::Published) -> f64 {
            let root = published.snapshot.root().unwrap();
            let comp =
                pm_kernel::model::comp_node(root, Some(&published.snapshot.render_comp())).unwrap();
            comp.get("w").and_then(crate::node_number).unwrap()
        }
        fn width(controller: &crate::session::Controller) -> f64 {
            published_width(controller.published.as_ref().unwrap())
        }

        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("undo-fixture.pmv");
        write_fixture_project(&path, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-undo",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        let session = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap());
        assert_eq!(cx.update(|cx| width(fixture.entity.read(cx))), 1920.);
        let unavailable = cx.update(|cx| fixture.entity.read(cx).unavailable_commands());
        for command in ["undo", "contextUndo", "redo", "contextRedo"] {
            assert!(
                unavailable.contains(command),
                "{command} should start disabled"
            );
        }
        let integration = fixture.integration.clone();
        let rejected = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "undo".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(!rejected);

        let edit = Request::new(
            Caller::native(),
            Call::Transact {
                label: Some("Width".into()),
                body: vec![
                    CompCommand::Set {
                        patch: Box::new(pm_kernel::commands::comps::CompPatch {
                            width: Some(640.),
                            ..Default::default()
                        }),
                    }
                    .into(),
                ]
                .into(),
                expected_revision: None,
            },
        );
        fixture
            .kernel
            .call_blocking(&session.project, edit)
            .unwrap();
        let kernel_width = published_width(&fixture.kernel.published(&session.project).unwrap());
        assert_eq!(kernel_width, 640.);
        let unavailable = cx.update(|cx| fixture.entity.read(cx).unavailable_commands());
        assert!(!unavailable.contains("undo"));
        assert!(unavailable.contains("redo"));

        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "undo".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        fixture.kernel.sync().wait().unwrap();
        cx.run_until_parked();

        let kernel = fixture.kernel.published(&session.project).unwrap();
        assert_eq!(published_width(&kernel), 1920.);
        let (controller_width, controller_revision) = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            (
                width(controller),
                controller.published.as_ref().unwrap().revision(),
            )
        });
        assert_eq!(controller_width, 1920.);
        assert_eq!(controller_revision, kernel.revision());
        let unavailable = cx.update(|cx| fixture.entity.read(cx).unavailable_commands());
        assert!(!unavailable.contains("redo"));
        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "redo".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        fixture.kernel.sync().wait().unwrap();
        cx.run_until_parked();
        let kernel = fixture.kernel.published(&session.project).unwrap();
        assert_eq!(published_width(&kernel), 640.);
    }

    #[gpui::test]
    fn portable_exports_keep_inert_extension_records_only_when_requested(cx: &mut TestAppContext) {
        use pm_kernel::project_io::{OpenOptions, open_project};
        use pm_mcp::project_extensions::Bundle;
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("source.pmv");
        let manifest =
            pm_model::json::parse(r#"{"version":1,"entries":[],"vendorField":"preserved"}"#)
                .unwrap();
        let files =
            pm_model::json::parse(r#"{"toy":{"manifest.json":"eyJ0b3kiOiB0cnVlfQ=="}}"#).unwrap();
        let document = pm_model::json::parse(
            r#"{"id":"demo","name":"Demo","compId":"main","w":320,"h":180,"fps":24,"dur":1,"layers":[],"assets":{},"comps":{}}"#,
        )
        .unwrap();
        save_fixture_document(&path, document, Some((manifest.clone(), files.clone())));
        let (snapshot, inventory) = fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "portable",
                    pm_kernel::session::SessionSource::File(path),
                    cx,
                )
                .unwrap();
            let snapshot = controller.published.as_ref().unwrap().snapshot.clone();
            let inventory = crate::project_extensions::Inventory::new(controller, &snapshot);
            (snapshot, inventory)
        });
        let direct = inventory.collect(&snapshot, true);
        let queued = Bundle::from_queue(&direct.queued()).unwrap();
        let excluded = inventory.collect(&snapshot, false);
        for (name, bundle, include) in [
            ("direct", direct, true),
            ("queued", queued, true),
            ("excluded", excluded, false),
        ] {
            let path = fixture.profile.join(format!("{name}.pmv"));
            pm_builtins::delivery::portable_with_extensions(
                &snapshot,
                &Default::default(),
                &path,
                false,
                &std::sync::atomic::AtomicBool::new(false),
                |plan| bundle.add_to(plan),
            )
            .unwrap();
            let extra = open_project(&path, OpenOptions::default())
                .unwrap()
                .file
                .envelope
                .extra;
            assert_eq!(
                extra.get("extensions/manifest"),
                include.then_some(&manifest)
            );
            assert_eq!(extra.get("extensions/files"), include.then_some(&files));
        }
    }

    #[gpui::test]
    fn extension_entries_round_trip_through_the_real_controller(cx: &mut TestAppContext) {
        use pm_kernel::project_io::{OpenOptions, open_project};
        let fixture = real_controller_fixture(cx);
        let manifest = pm_model::json::parse(
            r#"{"version":1,"entries":[{"id":"toy","name":"Toy","version":"1.0","author":"Example","source":"store","storeId":"store-toy","hash":null,"bytes":0,"items":[{"composition":"Main","layer":"L1","kind":"effect","definition":"toy.effect"}],"status":"unavailable"}]}"#,
        )
        .unwrap();
        let files =
            pm_model::json::parse(r#"{"toy":{"manifest.json":"eyJ0b3kiOiB0cnVlfQ=="}}"#).unwrap();
        let path = fixture.profile.join("extension-fixture.pmv");
        write_fixture_project(&path, Some((manifest.clone(), files.clone())));

        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-extensions",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        let project = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .session
                .as_ref()
                .map(|s| s.project.clone())
        });
        assert_eq!(project.as_deref(), Some("compile-shell-extensions"));
        fixture
            .entity
            .update(cx, |controller, _| controller.compile_save().unwrap());
        let saved = open_project(&path, OpenOptions::default()).unwrap();
        assert_eq!(
            saved.file.envelope.extra.get("extensions/manifest"),
            Some(&manifest)
        );
        assert_eq!(
            saved.file.envelope.extra.get("extensions/files"),
            Some(&files)
        );

        fixture
            .entity
            .update(cx, |controller, _| controller.compile_close().unwrap());
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-extensions-reopen",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        assert!(cx.update(|cx| fixture.entity.read(cx).published.is_some()));
    }

    #[gpui::test]
    fn workspace_writes_are_read_from_the_latest_publication(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("workspace-fixture.pmv");
        write_fixture_project(&path, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-workspaces",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        let before = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .workspace_store()
                .project
                .clone()
                .unwrap()
        });
        let mut after = before.clone();
        after["id"] = "ws-compile-shell".into();
        after["name"] = "Compile Shell".into();
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .write_workspace(pm_shell::workspace::Write::Active {
                    before,
                    after: after.clone(),
                });
        });
        fixture.kernel.sync().wait().unwrap();
        cx.run_until_parked();
        let project = cx.update(|cx| fixture.entity.read(cx).workspace_store().project.clone());
        assert_eq!(
            project
                .as_ref()
                .and_then(|w| w.get("id"))
                .and_then(|id| id.as_str()),
            Some("ws-compile-shell")
        );
        fixture
            .entity
            .update(cx, |controller, _| controller.compile_close().unwrap());
    }

    #[gpui::test]
    fn the_alert_compatibility_path_presents_a_real_linux_alert(cx: &mut TestAppContext) {
        use crate::alert::{Alert, Button};
        use crate::seams::alert::AlertHost as _;
        let fixture = real_controller_fixture(cx);
        let rx = cx.update(|cx| {
            let window = fixture.entity.read(cx).host.borrow().window_handle();
            Alert::new(
                "Delete media?",
                "This cannot be undone.",
                vec![
                    Button::new("Cancel", false).cancel(),
                    Button::new("Delete", true).destructive(),
                ],
            )
            .sheet(&window, cx)
        });
        assert!(rx.try_recv().is_err());
        let owner_id = cx.update(|cx| fixture.entity.entity_id().as_u64());
        fixture.entity.update(cx, |controller, cx| {
            let owner = crate::seams::window::WindowRef::new(owner_id);
            assert!(
                controller
                    .compile_alert_host
                    .borrow_mut()
                    .press_button(&owner, 1, cx),
                "the compatibility alert did not reach the Linux host"
            );
        });
        cx.run_until_parked();
        assert_eq!(rx.try_recv(), Ok(Some(true)));
    }

    #[gpui::test]
    fn the_shipping_open_path_recovers_after_the_alert_answer(cx: &mut TestAppContext) {
        use pm_kernel::{Call, Caller, CompCommand, Request};
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("recovery-fixture.pmv");
        write_fixture_project(&path, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "compile-shell-recovery",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        let session = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap());
        let request = Request::new(
            Caller::native(),
            Call::Transact {
                label: Some("Width".into()),
                body: vec![
                    CompCommand::Set {
                        patch: Box::new(pm_kernel::commands::comps::CompPatch {
                            width: Some(640.),
                            ..Default::default()
                        }),
                    }
                    .into(),
                ]
                .into(),
                expected_revision: None,
            },
        );
        fixture
            .kernel
            .call_blocking(&session.project, request)
            .unwrap();
        let closed = fixture
            .kernel
            .shell(pm_kernel::session::ShellCall::DeferClose(session))
            .wait()
            .unwrap()
            .unwrap();
        assert!(matches!(
            closed,
            pm_kernel::session::ShellReply::Closed { .. }
        ));
        fixture.entity.update(cx, |controller, _| {
            controller.session = None;
            controller.published = None;
        });

        fixture.entity.update(cx, |controller, cx| {
            controller.compile_open_in_window(
                "compile-shell-recovery".into(),
                pm_kernel::session::SessionSource::File(path.clone()),
                cx,
            );
        });
        let mut asked = false;
        for _ in 0..120 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            asked = cx.update(|cx| fixture.entity.read(cx).recovery_pending);
            if asked {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(asked, "the recovery question did not reach the controller");

        let owner_id = cx.update(|cx| fixture.entity.entity_id().as_u64());
        fixture.entity.update(cx, |controller, cx| {
            let owner = crate::seams::window::WindowRef::new(owner_id);
            assert!(
                controller
                    .compile_alert_host
                    .borrow_mut()
                    .press_button(&owner, 0, cx),
                "the recovery alert had no Recover button"
            );
        });
        settle_kernel_events(&fixture, cx);
        let mut opened = false;
        for _ in 0..120 {
            cx.run_until_parked();
            opened = cx.update(|cx| {
                let controller = fixture.entity.read(cx);
                controller.session.is_some() && !controller.opening && !controller.recovery_pending
            });
            if opened {
                break;
            }
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
        }
        assert!(opened, "Recover did not finish opening the project");
        let width = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .and_then(|published| {
                    let root = published.snapshot.root()?;
                    pm_kernel::model::comp_node(root, Some(&published.snapshot.render_comp()))
                        .and_then(|comp| comp.get("w"))
                        .and_then(crate::node_number)
                })
        });
        assert_eq!(width, Some(640.));
    }

    #[gpui::test]
    fn composition_settings_sheet_writes_through_the_shared_dialog_model(cx: &mut TestAppContext) {
        use crate::seams::sheet::SheetHost as _;
        let fixture = open_transport_fixture(cx, "compile-shell-composition-settings");
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        fixture.entity.update(cx, |controller, cx| {
            controller.composition_sheet(true, None, cx);
            assert!(controller.composition_sheet.is_some());
            let sheet = controller.composition_sheet.as_ref().unwrap().sheet;
            controller
                .compile_sheet_host
                .borrow_mut()
                .set_text(sheet, "size.0", "640");
            assert!(
                controller.composition_action(
                    &crate::seams::sheet::SheetEvent::Action("apply".into()),
                    cx,
                )
            );
            assert!(controller.composition_sheet.is_none());
        });
        fixture.kernel.sync().wait().unwrap();
        for _ in 0..20 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
        }
        let width = fixture.kernel.published(&project).and_then(|published| {
            let root = published.snapshot.root()?;
            pm_kernel::model::comp_node(root, Some(&published.snapshot.render_comp()))
                .and_then(|comp| comp.get("w"))
                .and_then(crate::node_number)
        });
        assert_eq!(width, Some(640.));
    }

    #[gpui::test]
    fn precompose_command_presents_sheet_and_cancel_writes_nothing(cx: &mut TestAppContext) {
        use crate::seams::modal::ModalHost as _;
        use crate::seams::sheet::SheetEvent;
        let fixture = open_transport_fixture(cx, "compile-shell-precompose");
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        make_dirty_with_solid(&fixture, cx);
        let revision = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .unwrap()
                .revision()
        });
        assert!(send_integration(&fixture, cx, "precompose", vec![]));
        cx.run_until_parked();
        fixture.entity.update(cx, |controller, cx| {
            assert!(controller.precompose_sheet.is_some());
            assert!(
                controller
                    .compile_sheet_host
                    .borrow()
                    .modal()
                    .active(&crate::seams::window::WindowRef::new(
                        controller.shell_window_id(cx)
                    ))
                    .is_some()
            );
            assert!(controller.precompose_action(&SheetEvent::Cancelled, cx));
            assert!(controller.precompose_sheet.is_none());
            assert!(
                controller
                    .compile_sheet_host
                    .borrow()
                    .modal()
                    .active(&crate::seams::window::WindowRef::new(
                        controller.shell_window_id(cx)
                    ))
                    .is_none()
            );
        });
        assert_eq!(
            fixture.kernel.published(&project).unwrap().revision(),
            revision,
            "cancel writes no precompose"
        );
    }

    #[gpui::test]
    fn copy_and_paste_layers_use_the_compile_clipboard(cx: &mut TestAppContext) {
        // Clipboard availability probing and kernel publication wake GPUI from
        // real platform threads; this integration test opts into that I/O.
        cx.executor().allow_parking();
        let fixture = open_transport_fixture(cx, "compile-shell-clipboard");
        let source = make_dirty_with_solid(&fixture, cx);
        let before = project_layers(&fixture, cx).len();
        assert!(send_integration(&fixture, cx, "copyLayers", vec![]));
        assert!(send_integration(&fixture, cx, "pasteLayers", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "the copied layer never pasted",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published.snapshot.layers(None).len() == before + 1
                        && published
                            .selection
                            .layers()
                            .first()
                            .is_some_and(|id| id != &source)
                })
            },
        );
    }

    #[gpui::test]
    fn return_edits_a_selected_text_layer_in_the_compile_shell(cx: &mut TestAppContext) {
        // The kernel and the hidden canvas input wake GPUI from real platform
        // threads; this test explicitly opts into that non-deterministic I/O.
        cx.executor().allow_parking();
        let fixture = open_transport_fixture(cx, "compile-shell-text-edit");
        assert!(send_integration(&fixture, cx, "newText", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "the new text layer never published",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .any(|layer| layer.kind == "text")
                })
            },
        );
        let text = project_layers(&fixture, cx)
            .into_iter()
            .find(|layer| layer.kind == "text")
            .expect("text layer");
        wait_for_controller(
            &fixture,
            cx,
            "the new text layer was never selected",
            |controller| {
                controller
                    .published
                    .as_ref()
                    .is_some_and(|published| published.selection.layers().contains(&text.id))
            },
        );
        assert!(send_integration(&fixture, cx, "text.editSelected", vec![]));
        let mut editing = false;
        for _ in 0..100 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            editing = cx.update(|cx| {
                fixture
                    .entity
                    .read(cx)
                    .builtins
                    .gizmos
                    .as_ref()
                    .is_some_and(|gizmos| gizmos.read(cx).text_input_value_for_test().is_some())
            });
            if editing {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            editing,
            "the compile-shell gizmo host never created a text input"
        );
    }

    #[gpui::test]
    fn unavailable_effects_warn_on_open_and_only_stale_builtin_flags_are_removed(
        cx: &mut TestAppContext,
    ) {
        let fixture = real_controller_fixture(cx);
        let mut document = crate::linux::project::new_project();
        document.as_object_mut().unwrap().insert(
            "layers",
            pm_model::json::parse(
                r#"[{"id":"A","type":"shape","from":0,"dur":5,"d":{},"fx":[
                    {"type":"toy.unknown","missing":true,"p":{"original":123}},
                    {"type":"blur","missing":true,"p":{}}
                ]}]"#,
            )
            .unwrap(),
        );
        let path = fixture.profile.join("missing-definitions.pmv");
        save_fixture_document(&path, document, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "missing-definitions",
                    pm_kernel::session::SessionSource::File(path),
                    cx,
                )
                .unwrap();
            let warning = controller.extensions.preview_warning.as_deref().unwrap();
            assert!(warning.contains("toy.unknown"));
            assert!(!warning.contains("blur"));
            assert!(controller.action_toast.is_some());
            assert!(crate::viewer2::extension_warning(controller).is_some());
        });
        settle_kernel_events(&fixture, cx);
        let published = fixture.kernel.published("missing-definitions").unwrap();
        let root = published.snapshot.root().unwrap();
        let composition = pm_kernel::model::comp_node(root, Some(&published.snapshot.render_comp()))
            .unwrap_or(root);
        let layer = pm_kernel::model::layers_of(composition).next().unwrap().to_value();
        let effects = layer.get("fx").unwrap().as_array().unwrap();
        assert_eq!(
            effects[0].get("missing").and_then(pm_model::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            effects[0]
                .get("p")
                .unwrap()
                .get("original")
                .and_then(pm_model::Value::as_f64),
            Some(123.)
        );
        assert!(effects[1].get("missing").is_none());
        assert!(!published.dirty);
    }

    #[gpui::test]
    fn project_panel_source_preview_seeks_and_cancels_on_close(cx: &mut TestAppContext) {
        use pm_panel_media::{Effect, HostRequest, Stamp};

        let fixture = real_controller_fixture(cx);
        fixture.entity.update(cx, |controller, cx| {
            let mut document = crate::linux::project::new_project();
            document.as_object_mut().unwrap().insert(
                "assets",
                pm_model::json::parse(r#"{"clip":{"id":"clip","kind":"video","dur":4}}"#).unwrap(),
            );
            controller
                .compile_open(
                    "source-preview",
                    pm_kernel::session::SessionSource::New(document),
                    cx,
                )
                .unwrap();
            controller
                .media_base
                .originals
                .insert("clip".into(), fixture.profile.join("clip.mov"));
            let published = controller.published.as_ref().unwrap();
            let owner = Stamp {
                project: published.project.clone(),
                document: published.snapshot.doc_id,
                revision: published.revision(),
            };
            let request = |effect| {
                serde_json::to_value(HostRequest {
                    owner: owner.clone(),
                    effect,
                })
                .unwrap()
            };
            let show = request(Effect::ShowPreview("clip".into()));
            let toggle = request(Effect::TogglePreview("clip".into()));
            let seek = |id: &str, seconds| {
                request(Effect::SeekSource {
                    id: id.into(),
                    seconds,
                })
            };
            let cursor = |controller: &crate::session::Controller| {
                controller
                    .builtins
                    .project_preview
                    .as_ref()
                    .map(|p| p.seconds)
            };
            controller.project_panel_effect(&show, cx).unwrap();
            assert_eq!(cursor(controller), Some(0.));
            controller
                .project_panel_effect(&seek("clip", 2.), cx)
                .unwrap();
            controller
                .project_panel_effect(&seek("other", 3.), cx)
                .unwrap();
            assert_eq!(cursor(controller), Some(2.));
            controller
                .project_panel_effect(&seek("clip", 6.), cx)
                .unwrap();
            assert_eq!(cursor(controller), Some(4.));
            controller.project_panel_effect(&toggle, cx).unwrap();
            assert_eq!(cursor(controller), None);
            controller.project_panel_effect(&toggle, cx).unwrap();
            assert!(controller.project_preview_element(cx).is_some());
            controller
                .project_panel_effect(&request(Effect::ClearPreview), cx)
                .unwrap();
            controller
                .project_panel_effect(&seek("clip", 1.), cx)
                .unwrap();
            assert_eq!(cursor(controller), None);
        });
        cx.run_until_parked();
        fixture.entity.update(cx, |controller, _| {
            assert!(controller.builtins.project_preview.is_none());
        });
    }

    #[gpui::test]
    fn project_panel_effects_open_composition_ui_and_refuse_stale_stamps(cx: &mut TestAppContext) {
        use crate::seams::modal::ModalHost as _;
        use crate::seams::sheet::{SheetEvent, SheetHost as _};
        let fixture = open_transport_fixture(cx, "compile-shell-project-effects");
        fixture.entity.update(cx, |controller, cx| {
            let published = controller
                .published
                .clone()
                .expect("fixture project published");
            let owner = pm_panel_media::Stamp {
                project: published.project.clone(),
                document: published.snapshot.doc_id,
                revision: published.revision(),
            };
            let request = pm_panel_media::HostRequest {
                owner: owner.clone(),
                effect: pm_panel_media::Effect::NewComposition,
            };
            let value = serde_json::to_value(request).unwrap();
            controller
                .project_panel_effect(&value, cx)
                .expect("current project effect is accepted");
            assert!(controller.composition_sheet.is_some());
            let sheet = controller.composition_sheet.as_ref().unwrap().sheet;
            assert!(controller.composition_action(&SheetEvent::Cancelled, cx));
            assert!(controller.composition_sheet.is_none());
            assert!(
                controller
                    .compile_sheet_host
                    .borrow()
                    .modal()
                    .active(&crate::seams::window::WindowRef::new(
                        controller.shell_window_id(cx)
                    ))
                    .is_none()
            );

            let stale = pm_panel_media::HostRequest {
                owner: pm_panel_media::Stamp {
                    revision: owner.revision + 1,
                    ..owner
                },
                effect: pm_panel_media::Effect::NewComposition,
            };
            let value = serde_json::to_value(stale).unwrap();
            assert_eq!(
                controller.project_panel_effect(&value, cx),
                Err("Project panel action belongs to an earlier publication".into())
            );
        });
    }

    #[gpui::test]
    fn settings_command_presents_and_closes_the_linux_settings_sheet(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        assert!(send_integration(&fixture, cx, "settings", vec![]));
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.settings_sheet_open());
            assert!(fixture.integration.modal_active(cx));
            let storage = controller.storage_settings_fact();
            let rows = storage["rows"].as_array().expect("storage rows");
            assert!(rows.iter().any(|row| row["action"] == "storage.clean.cache"));
            assert!(rows.iter().any(|row| {
                row["action"] == "storage.reveal.native" && row["actionLabel"] == "Open Folder"
            }));
            assert!(!rows.iter().any(|row| row["group"] == "Original App"));
        });
        assert!(send_integration(&fixture, cx, "settings", vec![]));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!fixture.entity.read(cx).settings_sheet_open());
            assert!(!fixture.integration.modal_active(cx));
        });
    }

    #[gpui::test]
    fn skimming_commands_toggle_and_persist_the_linux_choice(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-skimming");
        assert!(cx.update(|cx| fixture.entity.read(cx).skimming.on));
        assert!(send_integration(&fixture, cx, "toggleSkimming", vec![]));
        cx.run_until_parked();
        cx.update(|cx| assert!(!fixture.entity.read(cx).skimming.on));
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixture.profile.join("Viewer").join("skimming.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["skimming"], false);
        assert!(send_integration(
            &fixture,
            cx,
            "toggleAudioSkimming",
            vec![]
        ));
        cx.run_until_parked();
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixture.profile.join("Viewer").join("skimming.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["audioSkimming"], false);
    }

    #[gpui::test]
    fn provider_key_command_opens_the_secure_linux_prompt(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-provider-key");
        fixture.entity.update(cx, |controller, cx| {
            controller
                .ensure_builtins_runtime(cx)
                .expect("the controller starts its panel runtime");
        });
        let before = cx.update(|cx| cx.windows().len());
        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                fixture.integration.command(
                    &Command {
                        name: "providerKey.openai".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        cx.run_until_parked();
        let (after, prompt_windows) = cx.update(|cx| {
            let windows = cx.windows();
            (
                windows.len(),
                windows
                    .iter()
                    .filter(|window| window.root_entity_type_name().contains("KeyPrompt"))
                    .count(),
            )
        });
        assert_eq!(after, before + 1);
        assert_eq!(prompt_windows, 1);
    }

    #[gpui::test]
    fn the_builtins_runtime_receives_the_linux_agent_environment(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-agent-environment");
        fixture.entity.update(cx, |controller, cx| {
            let runtime = controller
                .ensure_builtins_runtime(cx)
                .expect("the controller starts its panel runtime");
            assert!(runtime.agent_accounts().is_some());
        });
    }

    #[gpui::test]
    fn agent_commands_target_the_current_document_and_turn(cx: &mut TestAppContext) {
        use pm_kernel::{Call, Caller, CompCommand, Origin, Request};
        let fixture = open_transport_fixture(cx, "agent-undo");
        let (project, document, host) = cx.update(|cx| {
            let c = fixture.entity.read(cx);
            (c.session.as_ref().unwrap().project.clone(),
             c.published.as_ref().unwrap().snapshot.doc_id, c.mcp.clone())
        });
        assert!(send_integration(&fixture, cx, "agent.steer", vec![]));
        assert!(cx.update(|cx| fixture.entity.read(cx).message.contains("no active agent")));
        let caller = Caller::realm(1200, 1, Origin::Mcp);
        let edit = Request::new(caller, Call::Transact {
            label: Some("Width".into()),
            body: vec![CompCommand::Set {
                patch: Box::new(pm_kernel::commands::comps::CompPatch {
                    width: Some(640.),
                    ..Default::default()
                }),
            }.into()].into(),
            expected_revision: None,
        });
        let original = fixture.kernel.published(&project).unwrap().snapshot.document.clone();
        fixture.kernel.call_blocking(&project, edit).unwrap();
        assert_ne!(fixture.kernel.published(&project).unwrap().snapshot.document.to_value(), original.to_value());
        host.record_turn(&project, document, None, caller.writer, "Width");
        assert!(send_integration(&fixture, cx, "agent.undoTurn", vec![]));
        wait_for_controller(&fixture, cx, "finish agent undo", |c| c.builtins.undoing_turn.is_none());
        assert!(host.latest_turn(&project, document).is_none());
        assert_eq!(fixture.kernel.published(&project).unwrap().snapshot.document.to_value(), original.to_value());
    }

    fn open_transport_fixture(cx: &mut TestAppContext, name: &str) -> RealControllerFixture {
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join(format!("{name}.pmv"));
        write_fixture_project(&path, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    name,
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
        });
        fixture
    }

    fn send_integration(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        name: &str,
        args: Vec<serde_json::Value>,
    ) -> bool {
        let integration = fixture.integration.clone();
        fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: name.into(),
                        args,
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap()
    }

    fn write_fixture_project_with_id(path: &std::path::Path, id: &str) {
        use pm_kernel::project_io::{SaveOptions, SaveTarget};
        let json = include_str!("../../kernel/src/project_io/fixtures/main-document.json")
            .replacen("\"id\": \"synthetic\"", &format!("\"id\": \"{id}\""), 1);
        let document = pm_model::json::parse(&json)
            .unwrap()
            .get("proj")
            .unwrap()
            .clone();
        let mut store = pm_kernel::DocumentStore::new_untitled(document);
        let plan = store
            .prepare_save(
                SaveTarget::SaveAs {
                    path: path.to_path_buf(),
                    replace: true,
                },
                SaveOptions::default(),
            )
            .unwrap();
        store.finish_save(plan.run().unwrap()).unwrap();
    }

    #[gpui::test]
    fn transport_play_pause_and_seek_reach_the_real_viewer_runtime(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-transport");
        assert!(cx.update(|cx| fixture.entity.read(cx).viewer.is_some()));

        fn send(
            fixture: &RealControllerFixture,
            cx: &mut TestAppContext,
            name: &str,
            args: Vec<serde_json::Value>,
        ) -> bool {
            let integration = fixture.integration.clone();
            fixture
                .window
                .update(cx, |_, window, cx| {
                    integration.command(
                        &Command {
                            name: name.into(),
                            args,
                            token: None,
                        },
                        window,
                        cx,
                    )
                })
                .unwrap()
        }
        assert!(send(&fixture, cx, "play", vec![]));
        assert!(cx.update(|cx| fixture.entity.read(cx).running()));
        assert!(cx.update(|cx| fixture.entity.read(cx).playing()));

        assert!(send(
            &fixture,
            cx,
            "transport.seek",
            vec![serde_json::json!(1.25)]
        ));
        let (time, rate) = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.running(), "a transport seek should preserve playback");
            (controller.time(), controller.rate)
        });
        let expected = crate::session::frame_start_at(rate, 1.25).unwrap() as f64
            / pm_protocol::common::TICKS_PER_SECOND as f64;
        assert!(
            (time - expected).abs() < 0.0001,
            "seek landed at {time}, not frame start {expected}"
        );

        assert!(send(&fixture, cx, "play", vec![]));
        assert!(!cx.update(|cx| fixture.entity.read(cx).running()));
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        assert!(fixture.kernel.published(&project).is_some());
    }

    #[gpui::test]
    fn offline_status_matches_the_project_missing_filter_after_resolution(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "offline-status");
        wait_for_controller(&fixture, cx, "project media observation did not settle", |v| {
            v.builtins.media_observation_current
        });
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_eq!(controller.builtins.media_runtime.missing(["linked"]), 1);
            assert_eq!(fixture.integration.status_alert(cx), "1 file offline");
        });
        fixture.entity.update(cx, |controller, _| {
            controller.builtins.media_observation_current = false;
            controller.builtins.media_observed += 1;
        });
        cx.update(|cx| assert!(fixture.integration.status_alert(cx).is_empty()));
    }

    #[gpui::test]
    fn timeline_layer_menu_targets_the_pressed_row_and_opens_its_precomp(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "timeline-precomp");
        let timeline = fixture.entity.update(cx, |controller, cx| {
            controller.ensure_builtins_runtime(cx).unwrap();
            controller.builtins.timeline.clone().unwrap()
        });
        timeline.update(cx, |timeline, cx| {
            let delegate = timeline.delegate_for_test();
            let rows = delegate.layer_menu_rows("nested", cx);
            let copy = rows.iter().position(|row| row["id"] == "copyLayers").unwrap();
            assert_eq!(
                crate::layer_commands::layer_menu_choice(&rows, copy),
                Some(("copyLayers".to_owned(), vec![serde_json::json!("nested")]))
            );
            delegate.effect(pm_panel_timeline::HostEffect::OpenComposition("C2".into()), cx);
        });
        wait_for_controller(&fixture, cx, "timeline did not open the nested composition", |v| {
            v.published.as_ref().is_some_and(|p| p.snapshot.open_comp().as_deref() == Some("C2"))
        });
    }

    #[gpui::test]
    fn studio_layer_and_split_commands_reach_the_controller(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "studio-menu");
        fixture.entity.update(cx, |controller, cx| {
            controller.ensure_builtins_runtime(cx).unwrap();
        });
        assert!(send_integration(&fixture, cx, "new3d", vec![serde_json::json!("box")]));
        // Adding the first mesh also creates the scene's default lighting.
        wait_for_controller(&fixture, cx, "Add 3D Layer did not create a cube", |v| {
            v.published.as_ref().is_some_and(|p| {
                p.snapshot.layers(None).iter().any(|layer| {
                    layer.name == "Cube" && crate::gizmo::is_studio(p, &layer.id)
                })
            })
        });
        let revision = cx.update(|cx| fixture.entity.read(cx).published.as_ref().unwrap().revision());
        for count in [2, 4, 1] {
            assert!(send_integration(&fixture, cx, "studio.view",
                vec![serde_json::json!("views"), serde_json::json!(count.to_string())]));
            wait_for_controller(&fixture, cx, "Studio split did not follow View > 3D", |v| {
                v.host.borrow().viewer_split.get() as usize == count && v.studio_panes.len() == count - 1
            });
            cx.update(|cx| {
                let v = fixture.entity.read(cx);
                assert_eq!(v.published.as_ref().unwrap().revision(), revision);
                assert!(v.checked_commands(cx).contains(&format!("studio.view/views/{count}")));
            });
        }
    }

    #[gpui::test]
    fn viewer_options_reach_the_linux_surface_and_bridge_panels_mount(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-viewer-options");
        fixture.entity.update(cx, |controller, cx| {
            controller.viewer_action(crate::viewer2::Action::SafeAreas, cx);
            controller.viewer_action(crate::viewer2::Action::Grid, cx);
            controller.viewer_action(
                crate::viewer2::Action::Channels(pm_engine_service::Channels::Red),
                cx,
            );
            controller.quality = pm_engine_service::policy::Quality::Half;
            controller.apply_viewer_options();
        });
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.safe_areas);
            assert!(controller.grid);
            assert_eq!(controller.channels, pm_engine_service::Channels::Red);
            assert!(!controller.viewer_surface.static_lines().is_empty());
            assert!(controller.viewer_surface.grid());
            let status = controller.viewer.as_ref().unwrap().status();
            assert_eq!(status.effective_quality, 0.5);
        });
        fixture.entity.update(cx, |controller, cx| {
            controller.viewer_action(
                crate::viewer2::Action::Output(crate::viewer2::OutputMode::Hlg),
                cx,
            );
        });
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_eq!(controller.output_mode, crate::viewer2::OutputMode::Sdr);
            assert!(controller.message.contains("not available"));
        });

        let integration = fixture.integration.clone();
        let bounds = pm_shell::layout::Rect {
            x: 0.,
            y: 0.,
            w: 320.,
            h: 180.,
        };
        // Construct panel elements inside the same arena used by the test draw.
        gpui::VisualTestContext::from_window(fixture.window.into(), cx).draw(
            gpui::Point::default(),
            gpui::size(gpui::px(320.), gpui::px(180.)),
            |window, cx| {
                assert!(integration.panel("viewer", bounds, window, cx).is_some());
                assert!(integration.panel("captions", bounds, window, cx).is_some());
                assert!(integration.panel("scopes", bounds, window, cx).is_some());
                assert!(integration.header("scopes", bounds, false, window, cx).is_some());
                integration.shown_panels(&["viewer"], cx);
                assert!(
                    integration
                        .panel("workspaces", bounds, window, cx)
                        .is_some()
                );
                gpui::div()
            },
        );
    }

    #[gpui::test]
    fn a_dirty_close_request_reaches_the_gpui_close_prompt(cx: &mut TestAppContext) {
        use pm_kernel::{Call, Caller, CompCommand, Request};
        let fixture = open_transport_fixture(cx, "compile-shell-close");
        let session = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap());
        let edit = Request::new(
            Caller::native(),
            Call::Transact {
                label: Some("Width".into()),
                body: vec![
                    CompCommand::Set {
                        patch: Box::new(pm_kernel::commands::comps::CompPatch {
                            width: Some(640.),
                            ..Default::default()
                        }),
                    }
                    .into(),
                ]
                .into(),
                expected_revision: None,
            },
        );
        fixture
            .kernel
            .call_blocking(&session.project, edit)
            .unwrap();
        fixture.entity.update(cx, |controller, cx| {
            controller.refresh_compile_publication();
            controller.request_close(crate::lifecycle::Intent::Window, cx);
        });
        assert!(cx.has_pending_prompt());
        assert!(cx.update(|cx| fixture.entity.read(cx).close_pending));

        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.session.is_some());
            assert!(!controller.close_pending);
        });
        assert!(fixture.kernel.published(&session.project).is_some());
    }

    #[gpui::test]
    fn cancelling_a_dirty_project_close_disposes_its_replacement(cx: &mut TestAppContext) {
        use pm_kernel::{Call, Caller, CompCommand, Request};
        let fixture = open_transport_fixture(cx, "compile-shell-close-replacement");
        let session = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap());
        let edit = Request::new(
            Caller::native(),
            Call::Transact {
                label: Some("Width".into()),
                body: vec![
                    CompCommand::Set {
                        patch: Box::new(pm_kernel::commands::comps::CompPatch {
                            width: Some(640.),
                            ..Default::default()
                        }),
                    }
                    .into(),
                ]
                .into(),
                expected_revision: None,
            },
        );
        fixture
            .kernel
            .call_blocking(&session.project, edit)
            .unwrap();
        let replacement = fixture.profile.join("cancelled-replacement.pmv");
        write_fixture_project_with_id(&replacement, "synthetic-cancelled-replacement");
        fixture.entity.update(cx, |controller, cx| {
            controller.refresh_compile_publication();
            controller.replace_project(crate::entry::Pending::File(replacement), cx);
        });
        assert!(cx.has_pending_prompt());
        assert!(cx.update(|cx| fixture.entity.read(cx).replace_with.is_some()));

        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.replace_with.is_none());
            assert!(!controller.close_pending);
            assert_eq!(controller.session.as_ref(), Some(&session));
        });
        assert!(fixture.kernel.published(&session.project).is_some());
    }

    #[gpui::test]
    fn one_builtins_tick_uses_the_real_panel_runtime(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-builtins");
        fixture.entity.update(cx, |controller, cx| {
            controller.tick_builtins(cx);
            controller.update_builtins(cx);
        });
        cx.run_until_parked();
        fixture
            .entity
            .update(cx, |controller, cx| controller.drain_builtins(cx));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.builtins.runtime.is_some());
            assert!(controller.builtins.fact_updates >= 2);
        });
        // Bridge::panel is exercised by the shell's real draw, not by calling
        // it here: an AnyElement made outside a frame lives in GPUI's
        // thread-local element arena until process end, which the leak
        // detector rightly reports as a leaked view handle.
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            for panel in ["timeline", "inspector", "viewer"] {
                assert!(
                    controller.builtins.views.contains_key(panel),
                    "{panel} did not mount as a shared SurfaceView"
                );
            }
            assert!(controller.builtins.timeline.is_some());
            assert!(controller.builtins.gizmos.is_some());
            assert!(controller.builtins.timeline_place.is_some());
            assert!(controller.builtins.viewer_place.is_some());
        });
        let controls = |cx: &mut App| {
            fixture
                .entity
                .read(cx)
                .builtins
                .gizmos
                .as_ref()
                .unwrap()
                .read(cx)
                .controls()
        };
        let visible = cx.update(controls);
        assert!(send_integration(&fixture, cx, "toggleLayerControls", vec![]));
        assert_ne!(cx.update(controls), visible);
        assert!(send_integration(&fixture, cx, "toolHand", vec![]));
        cx.update(|cx| assert_eq!(fixture.entity.read(cx).tool, "toolHand"));
        assert!(send_integration(
            &fixture,
            cx,
            "toolShape",
            vec![serde_json::json!("ellipse")],
        ));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_eq!(controller.tool, "toolShape");
            assert_eq!(controller.shape_variant, "ellipse");
        });
        // Mounted SurfaceViews remain in the window's last element tree. Drop
        // the controller's handles and render once so the headless test does
        // not leak entities whose product lifetime is the still-open window.
        fixture.entity.update(cx, |controller, _| {
            controller.builtins.views.clear();
        });
        fixture.window.update(cx, |_, _, cx| cx.notify()).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(fixture.window.into(), cx);
        visual.simulate_frame();
        cx.run_until_parked();
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        assert!(fixture.kernel.published(&project).is_some());
    }

    #[gpui::test]
    fn zoom_commands_write_deferred_viewer_placement(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-zoom-write");
        let integration = fixture.integration.clone();
        let accepted = fixture
            .window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "zoomIn".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        let mut written = None;
        for _ in 0..40 {
            cx.executor().advance_clock(
                crate::gizmo::NAVIGATION_IDLE + std::time::Duration::from_millis(10),
            );
            cx.run_until_parked();
            let state = fixture.kernel.state();
            written = state
                .ui
                .get(&project)
                .and_then(|ui| ui.viewer.as_object())
                .and_then(|viewer| viewer.get("zoom"))
                .and_then(|zoom| zoom.as_f64());
            if written.is_some_and(|zoom| zoom > 1.) {
                break;
            }
        }
        let zoom = written.expect("deferred viewer zoom write did not reach kernel UI state");
        assert!(zoom > 1., "zoomIn wrote {zoom}");
        let fit = fixture
            .kernel
            .state()
            .ui
            .get(&project)
            .and_then(|ui| ui.viewer.as_object())
            .and_then(|viewer| viewer.get("fit"))
            .and_then(|fit| fit.as_bool());
        assert_eq!(fit, Some(false));
    }

    #[gpui::test]
    fn the_video_frame_uses_controller_zoom_and_pan(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        fixture.entity.update(cx, |controller, _| {
            controller
                .host
                .borrow()
                .viewer_rect
                .set(Some(pm_shell::layout::Rect {
                    x: 10.,
                    y: 20.,
                    w: 400.,
                    h: 200.,
                }));
            controller.dimensions = [100., 50.];
            controller.view.place(Some(2.), [7., 11.]);
            let frame = controller
                .composition_frame()
                .expect("the compile shell has a viewer frame");
            assert_eq!(frame.scale, 2.);
            let x = f32::from(frame.origin.x);
            let y = f32::from(frame.origin.y);
            assert!((x - 117.).abs() < 0.01, "x={x}");
            assert!((y - 81.).abs() < 0.01, "y={y}");
            assert_eq!(frame.size, [100., 50.]);
        });
    }

    #[gpui::test]
    fn the_entry_registry_finds_controller_windows(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let window_id = cx.update(|cx| fixture.window.window_id().as_u64());
        let found = cx.update(|cx| crate::entry::editor(window_id, cx));
        assert!(found.is_some_and(|found| found == fixture.entity));
        let editors = cx.update(|cx| crate::entry::editors(cx));
        assert!(editors.contains(&fixture.entity));
        let windows = cx.update(|cx| crate::entry::editor_windows(cx));
        assert!(
            windows
                .iter()
                .any(|(editor, window)| *editor == fixture.entity
                    && window.window_id().as_u64() == window_id)
        );
    }

    #[gpui::test]
    fn a_waiting_note_reaches_the_front_registered_controller(cx: &mut TestAppContext) {
        let front = real_controller_fixture(cx);
        let asking = real_controller_fixture(cx);
        front
            .window
            .update(cx, |_, window, _| window.activate())
            .unwrap();
        cx.run_until_parked();
        let asking_id = cx.update(|cx| asking.entity.entity_id());
        cx.update(|cx| crate::session::tell_front_waiting(asking_id, "Paper", cx));
        cx.run_until_parked();
        let front_message = cx.update(|cx| front.entity.read(cx).message.clone());
        let asking_message = cx.update(|cx| asking.entity.read(cx).message.clone());
        assert_eq!(front_message, crate::session::waiting_note("Paper"));
        assert_ne!(asking_message, front_message);
    }

    #[gpui::test]
    fn a_window_manager_close_uses_the_controller_close_path(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-window-close");
        let project = cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        let window: gpui::AnyWindowHandle = fixture.window.into();
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        assert!(
            !visual.simulate_close(),
            "the compile-shell close guard did not veto the window manager close"
        );
        let mut closed = false;
        for _ in 0..80 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            closed = cx.update(|cx| !cx.windows().contains(&window));
            if closed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            closed,
            "the controller close path did not remove its own window"
        );
        assert!(
            fixture.kernel.published(&project).is_none(),
            "the window closed without closing its kernel session"
        );
    }

    #[gpui::test]
    fn closing_one_controller_removes_its_own_window_only(cx: &mut TestAppContext) {
        let first = open_transport_fixture(cx, "compile-shell-close-first");
        let second = open_transport_fixture(cx, "compile-shell-close-second");
        let first_id = cx.update(|cx| first.window.window_id().as_u64());
        let second_id = cx.update(|cx| second.window.window_id().as_u64());
        first.entity.update(cx, |controller, cx| {
            controller.request_close(crate::lifecycle::Intent::Window, cx);
        });
        for _ in 0..30 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            let (first_open, second_open) = cx.update(|cx| {
                let ids: Vec<u64> = cx
                    .windows()
                    .into_iter()
                    .map(|window| window.window_id().as_u64())
                    .collect();
                (ids.contains(&first_id), ids.contains(&second_id))
            });
            if !first_open {
                assert!(second_open, "the other controller window closed instead");
                return;
            }
        }
        panic!("the closing controller's own window was not removed");
    }

    #[gpui::test]
    fn a_project_close_consumes_its_queued_replacement(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-replaced");
        let first_project =
            cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        let second_path = fixture.profile.join("replacement.pmv");
        write_fixture_project_with_id(&second_path, "synthetic-replacement");
        assert!(send_integration(&fixture, cx, "export", vec![]));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(
                controller.builtins.views.contains_key("export"),
                "session={} home_visible={} modal={}",
                controller.session.is_some(),
                controller.home_visible,
                controller.builtins.export_modal.is_some()
            );
            assert!(controller.builtins.export_modal.is_some());
        });
        let (first_runtime, first_views) = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            (
                controller
                    .builtins
                    .runtime
                    .clone()
                    .expect("the first project did not mount its builtins runtime"),
                controller
                    .builtins
                    .views
                    .values()
                    .map(|view| view.entity_id())
                    .collect::<std::collections::BTreeSet<_>>(),
            )
        });
        fixture.entity.update(cx, |controller, cx| {
            controller.replace_project(crate::entry::Pending::File(second_path.clone()), cx);
        });
        for _ in 0..80 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            let done = cx.update(|cx| {
                let controller = fixture.entity.read(cx);
                controller.replace_with.is_none()
                    && controller
                        .session
                        .as_ref()
                        .is_some_and(|session| session.project != first_project)
            });
            if done {
                break;
            }
        }
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert!(controller.replace_with.is_none());
            let session = controller
                .session
                .clone()
                .expect("the replacement project did not open");
            assert_ne!(session.project, first_project);
            assert!(!controller.close_pending);
            assert_eq!(
                controller
                    .mcp
                    .window_session(controller.window_key)
                    .as_ref()
                    .map(|bound| &bound.project),
                Some(&session.project)
            );
            assert!(fixture.kernel.published(&first_project).is_none());
            assert!(fixture.kernel.published(&session.project).is_some());
            if let Some(runtime) = &controller.builtins.runtime {
                assert!(!std::sync::Arc::ptr_eq(&first_runtime, runtime));
            }
            assert!(
                controller
                    .builtins
                    .views
                    .values()
                    .all(|view| !first_views.contains(&view.entity_id())),
                "replacement retained a project panel view"
            );
            assert!(controller.builtins.export_modal.is_none());
        });
        fixture
            .entity
            .update(cx, |controller, cx| controller.update_builtins(cx));
        cx.update(|cx| {
            let replacement_runtime = fixture
                .entity
                .read(cx)
                .builtins
                .runtime
                .clone()
                .expect("the replacement project did not rebuild its builtins runtime");
            assert!(!std::sync::Arc::ptr_eq(
                &first_runtime,
                &replacement_runtime
            ));
        });
    }

    #[gpui::test]
    fn builtins_publications_drain_after_the_initial_mount(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-drain");
        fixture.entity.update(cx, |controller, cx| {
            controller.tick_builtins(cx);
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.run_until_parked();
        let before = cx.update(|cx| fixture.entity.read(cx).builtins.publications);
        fixture.entity.update(cx, |controller, cx| {
            // An unchanged fact set truthfully needs no new panel publication;
            // move the playhead so this test proves the drain rather than a
            // mount-timing accident.
            controller.seek(1.25);
            controller.update_builtins(cx);
        });
        let mut after = before;
        for _ in 0..30 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(60));
            cx.run_until_parked();
            after = cx.update(|cx| fixture.entity.read(cx).builtins.publications);
            if after > before {
                break;
            }
        }
        assert!(
            after > before,
            "publications remained queued after the initial builtin mount"
        );
    }

    #[gpui::test]
    fn project_open_settles_after_initial_panels_mount(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-settles");
        let mut settled = false;
        for _ in 0..250 {
            cx.run_until_parked();
            settled = cx.update(|cx| fixture.entity.read(cx).settling.is_none());
            if settled {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
        }
        assert!(
            settled,
            "the project open never settled after its initial panels mounted"
        );
    }

    #[gpui::test]
    fn viewer_commands_dispatch_and_invalidate_paused_frames(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-viewer-commands");
        let before = cx.update(|cx| {
            fixture.entity.read(cx).viewer_surface.take_invalidated();
            fixture.entity.read(cx).viewer_surface.invalidation_epoch()
        });
        assert!(send_integration(&fixture, cx, "viewer.showRed", vec![]));
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_eq!(controller.channels, pm_engine_service::Channels::Red);
            assert!(
                controller.viewer_surface.invalidation_epoch() > before,
                "changing channels did not invalidate the paused frame"
            );
        });
        assert!(send_integration(
            &fixture,
            cx,
            "viewer.output",
            vec![serde_json::json!("sdr")],
        ));
        cx.update(|cx| {
            assert_eq!(
                fixture.entity.read(cx).output_mode,
                crate::viewer2::OutputMode::Sdr
            );
        });
        fixture
            .entity
            .update(cx, |controller, _| controller.seek(1.));
        cx.update(|cx| {
            assert!(
                fixture.entity.read(cx).viewer_surface.take_invalidated(),
                "seeking while paused did not invalidate the presented frame"
            );
        });
        let (before, old_viewer) = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            (
                controller.viewer_surface.invalidation_epoch(),
                controller.viewer.as_ref().unwrap().id(),
            )
        });
        fixture.entity.update(cx, |controller, _| {
            controller.bind_composition();
        });
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            assert_ne!(controller.viewer.as_ref().unwrap().id(), old_viewer);
            assert!(
                controller.viewer_surface.invalidation_epoch() > before,
                "replacing the runtime did not invalidate the presented frame"
            );
        });
    }

    #[gpui::test]
    fn proxies_reach_the_runtime_and_survive_rebinding(cx: &mut TestAppContext) {
        use pm_engine_service::MediaMode;
        let fixture = open_transport_fixture(cx, "viewer-proxies");
        let mode = || {
            let viewer = fixture.engine.viewers.lock().unwrap().last().unwrap().upgrade().unwrap();
            *viewer.media_mode.lock().unwrap()
        };
        assert!(send_integration(&fixture, cx, "viewer.toggleProxies", vec![]));
        assert_eq!(mode(), MediaMode::ProxyPreferred);
        fixture.entity.update(cx, |controller, cx| {
            assert!(controller.checked_commands(cx).contains("viewer.toggleProxies"));
            controller.bind_composition();
        });
        assert_eq!(mode(), MediaMode::ProxyPreferred);
        assert!(send_integration(&fixture, cx, "viewer.toggleProxies", vec![]));
        assert_eq!(mode(), MediaMode::Originals);
    }

    #[gpui::test]
    fn linux_playback_stops_without_a_visible_viewer_and_refreshes_stills(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "viewer-clock");
        assert!(send_integration(&fixture, cx, "transport.loop", vec![false.into()]));
        assert!(send_integration(&fixture, cx, "shuttleForward", vec![]));
        assert!(send_integration(&fixture, cx, "shuttleForward", vec![]));
        fixture.entity.update(cx, |controller, cx| {
            assert!(!controller.playback.looping);
            let viewer = fixture.engine.viewers.lock().unwrap().last().unwrap().upgrade().unwrap();
            assert_eq!(viewer.status.lock().unwrap().rate.num, 2);
            controller.playback.stop = Some(1.);
            viewer.status.lock().unwrap().time = pm_protocol::common::Ticks::from_whole_seconds(2);
            assert!(!controller.linux_playback_tick(cx));
            assert!(!controller.running());
            assert!(controller.time() <= 1.);
            controller.viewer_surface.take_invalidated();
            controller.skim(Some(0.5), 0.);
            assert!(controller.viewer_surface.take_invalidated());
            controller.skim(None, 0.);
            assert!(controller.viewer_surface.take_invalidated());
        });
        assert!(send_integration(&fixture, cx, "nextFrame", vec![]));
        assert!(cx.update(|cx| fixture.entity.read(cx).viewer_surface.take_invalidated()));
    }

    #[gpui::test]
    fn hdr_project_keeps_delivery_and_gates_both_viewers(cx: &mut TestAppContext) {
        use crate::viewer2::OutputMode;
        use pm_protocol::color::ProjectOutput;

        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("hdr-project.pmv");
        let mut json: serde_json::Value = serde_json::from_str(include_str!(
            "../../kernel/src/project_io/fixtures/main-document.json"
        ))
        .unwrap();
        json["proj"]["color"] = serde_json::json!({"mode": "hdr", "hdrTransfer": "pq"});
        let document = pm_model::json::parse(&json["proj"].to_string()).unwrap();
        save_fixture_document(&path, document, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "hdr-project",
                    pm_kernel::session::SessionSource::File(path),
                    cx,
                )
                .unwrap();
            assert_eq!(controller.project_output, ProjectOutput::Pq);
            assert_eq!(controller.output_mode, OutputMode::Sdr);
            assert!(controller.message.contains(OutputMode::Pq.label()));
            assert!(controller.message.contains("SDR"));
            assert!(
                controller
                    .checked_commands(cx)
                    .contains("viewer.output.sdr")
            );
            let disabled = controller.unavailable_commands();
            assert!(!disabled.contains("viewer.output.sdr"));
            for command in ["viewer.output.pq", "viewer.output.hlg", "viewer.output.edr"] {
                assert!(disabled.contains(command));
            }
        });

        assert!(send_integration(&fixture, cx, "viewer.popout", vec![]));
        cx.run_until_parked();
        for mode in [OutputMode::Hlg, OutputMode::Edr] {
            assert!(send_integration(
                &fixture,
                cx,
                "viewer.output",
                vec![serde_json::json!(mode.name())],
            ));
            cx.update(|cx| {
                let controller = fixture.entity.read(cx);
                assert!(controller.message.contains(mode.label()));
                assert_eq!(controller.output_mode, OutputMode::Sdr);
                assert_eq!(controller.viewer_surface.output_mode(), OutputMode::Sdr);
                let popout = controller.popout.as_ref().unwrap();
                assert_eq!(popout.surface.output_mode(), OutputMode::Sdr);
                let root = controller
                    .published
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .root()
                    .unwrap();
                assert_eq!(pm_kernel::model::project_output(root), ProjectOutput::Pq);
            });
        }
        assert!(send_integration(&fixture, cx, "viewer.popout", vec![]));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn popout_creation_and_retargeting_are_controller_owned(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-popout");
        assert!(send_integration(&fixture, cx, "viewer.popout", vec![]));
        cx.run_until_parked();
        let popout_surface = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .popout
                .as_ref()
                .map(|popout| popout.surface.clone())
        });
        let Some(popout_surface) = popout_surface else {
            panic!("popout did not open");
        };

        let frame = pm_engine_service::runtime::ViewerFrame {
            time: pm_protocol::common::Ticks::new(30).unwrap(),
            size: (16, 9),
            texture: pm_engine_service::runtime::ViewerTexture::new(17_u32),
            mastering: pm_engine_service::color::Mastering::LinearP3,
            cost_ms: 1.,
            gpu_ms: 1.,
            quality_scale: 1.,
            failure: None,
        };
        cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            let handle = crate::viewer2::surface_contract(&controller.viewer_surface_fanout);
            pm_engine_service::runtime::ViewerFrameSink::enqueue_present(&*handle, frame);
        });
        assert!(
            popout_surface
                .presented_texture::<u32>(pm_protocol::common::Ticks::new(30).unwrap(), (16, 9))
                .is_some(),
            "the replacement-safe fanout did not retarget the popout surface"
        );

        assert!(send_integration(&fixture, cx, "viewer.popout", vec![]));
        cx.run_until_parked();
        assert!(cx.update(|cx| fixture.entity.read(cx).popout.is_none()));
        assert!(
            popout_surface
                .presented_texture::<u32>(pm_protocol::common::Ticks::new(30).unwrap(), (16, 9))
                .is_none(),
            "closing the popout closes its surface before window removal"
        );
    }

    #[gpui::test]
    fn playing_status_reports_measured_preview_state(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-status-playback");
        let integration = fixture.integration.clone();
        fixture
            .window
            .update(cx, |_, window, cx| {
                assert!(integration.command(
                    &Command {
                        name: "play".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                ));
                let trailing = integration.status_trailing(cx);
                assert!(trailing.starts_with("Measuring FPS…"), "{trailing}");
                assert!(trailing.contains("1920×1080 · "), "{trailing}");
                assert!(trailing.ends_with("fps"), "{trailing}");
            })
            .unwrap();
    }

    #[gpui::test]
    fn an_integration_command_reaches_the_compile_shell_controller(cx: &mut TestAppContext) {
        let (integration, controller) = probe();
        let window = cx.add_window(|_, _| EmptyView);
        let accepted = window
            .update(cx, |_, window, cx| {
                integration.command(
                    &Command {
                        name: "compileShell.ping".into(),
                        args: vec![],
                        token: None,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        assert!(accepted);
        assert_eq!(
            controller.borrow().commands.as_slice(),
            ["compileShell.ping"]
        );
    }

    fn wait_for_controller(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        what: &str,
        mut condition: impl FnMut(&crate::session::Controller) -> bool,
    ) {
        let mut met = false;
        for _ in 0..160 {
            settle_kernel_events(fixture, cx);
            met = cx.update(|cx| condition(fixture.entity.read(cx)));
            if met {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(met, "{what} (last status: {})", cx.update(|cx| fixture.entity.read(cx).message.clone()));
    }

    fn finish_builtin_ticket(
        ticket: pm_runtime_v8::Ticket<pm_runtime_v8::Evaluation>,
    ) -> Result<pm_runtime_v8::Evaluation, String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(result) = ticket.try_take() {
                return result.map_err(|error| error.to_string());
            }
            assert!(
                std::time::Instant::now() < deadline,
                "builtin panel command timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A protocol-faithful export child: admission, progress and terminal
    /// status use the real parent-side `ExportHandle`, while no GPU or codec
    /// is needed by the test suite.
    fn write_fake_export_engine(path: &std::path::Path) {
        std::fs::write(
            path,
            r#"#!/usr/bin/env python3
import json, os, sys, time
line = sys.stdin.readline()
message = json.loads(line)
request = message.get("start", message)
job = request["job"]
destination = request["destination"]

def status(state, progress, path=None):
    print(json.dumps({
        "type": "status",
        "job": job,
        "class": "userJob",
        "state": state,
        "progress": progress,
        "path": path,
        "error": None,
        "preview": None,
        "notes": []
    }), flush=True)

status("running", 0.5)
time.sleep(0.2)
os.makedirs(os.path.dirname(destination), exist_ok=True)
with open(destination, "wb") as output:
    output.write(b"protocol export")
status("done", 1.0, destination)
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn install_fake_export_engine(fixture: &RealControllerFixture, cx: &mut TestAppContext) {
        let executable = fixture.profile.join("fake-export-engine");
        write_fake_export_engine(&executable);
        fixture.entity.update(cx, |controller, _| {
            controller.builtins.export_engine_executable = Some(executable);
        });
    }

    fn cancel_save_prompt(fixture: &RealControllerFixture, cx: &mut TestAppContext) {
        for _ in 0..160 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(60));
            cx.run_until_parked();
            if cx.did_prompt_for_new_path() {
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let debug = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            (
                controller.message.clone(),
                controller.builtins.export_job.is_some(),
                controller.builtins.export_retry.is_some(),
                controller.builtins.export_modal.is_some(),
            )
        });
        panic!("the export destination picker never opened: {debug:?}");
    }

    fn answer_save_prompt(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        path: std::path::PathBuf,
    ) {
        for _ in 0..160 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(60));
            cx.run_until_parked();
            if cx.did_prompt_for_new_path() {
                cx.simulate_new_path_selection(move |_| Some(path));
                cx.run_until_parked();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let debug = cx.update(|cx| {
            let controller = fixture.entity.read(cx);
            (
                controller.message.clone(),
                controller.builtins.export_job.is_some(),
                controller.builtins.export_retry.is_some(),
                controller.builtins.export_modal.is_some(),
            )
        });
        panic!("the export destination picker never opened: {debug:?}");
    }

    fn export_options() -> serde_json::Value {
        let mut options = pm_promedia::export_panel::Options::new(1920, 1080, 30.);
        options.range = "all".into();
        serde_json::to_value(options).unwrap()
    }

    fn export_tasks_after(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        sequence: u64,
    ) -> Vec<pm_promedia::tasks::Task> {
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .builtins
                .export_tasks
                .lock()
                .unwrap()
                .iter()
                .filter(|task| {
                    task.kind == pm_promedia::tasks::TaskKind::Export && task.id.0 > sequence
                })
                .cloned()
                .collect()
        })
    }

    fn export_task_sequence(fixture: &RealControllerFixture, cx: &mut TestAppContext) -> u64 {
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .builtins
                .export_tasks
                .lock()
                .unwrap()
                .iter()
                .map(|task| task.id.0)
                .max()
                .unwrap_or(0)
        })
    }

    fn wait_for_export_completion(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        after: u64,
        output: &std::path::Path,
    ) -> pm_promedia::tasks::Task {
        let mut completed = None;
        for _ in 0..240 {
            settle_kernel_events(fixture, cx);
            let tasks = export_tasks_after(fixture, cx, after);
            completed = tasks.into_iter().find(|task| {
                task.state == pm_promedia::tasks::TaskState::Completed && output.is_file()
            });
            if completed.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        match completed {
            Some(task) => task,
            None => {
                let debug = cx.update(|cx| {
                    let controller = fixture.entity.read(cx);
                    let tasks = controller
                        .builtins
                        .export_tasks
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|task| {
                            format!(
                                "{}:{}:{:?}:{:?}",
                                task.id.0,
                                task.title,
                                task.state,
                                task.diagnostic_for_log()
                            )
                        })
                        .collect::<Vec<_>>();
                    (controller.message.clone(), tasks)
                });
                panic!("the export never completed through its engine job: {debug:?}");
            }
        }
    }

    fn seek_and_wait(fixture: &RealControllerFixture, cx: &mut TestAppContext, seconds: f64) {
        wait_for_controller(fixture, cx, "the viewer never opened", |controller| {
            controller.viewer.is_some()
        });
        assert!(send_integration(
            fixture,
            cx,
            "transport.seek",
            vec![serde_json::json!(seconds)],
        ));
        wait_for_controller(
            fixture,
            cx,
            "the playhead never reached the requested time",
            |controller| (controller.time() - seconds).abs() < 0.05,
        );
    }

    fn project_layers(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
    ) -> Vec<pm_kernel::model::LayerInfo> {
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .expect("project publication")
                .snapshot
                .layers(None)
        })
    }

    fn selected_layers(fixture: &RealControllerFixture, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .expect("project publication")
                .selection
                .layers()
                .to_vec()
        })
    }

    fn asset_count(fixture: &RealControllerFixture, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| {
            let published = fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .expect("project publication")
                .clone();
            let Some(root) = published.snapshot.root() else {
                return 0;
            };
            let project = root.to_value();
            project
                .get("assets")
                .and_then(pm_model::Value::as_object)
                .map_or(0, |assets| assets.len())
        })
    }

    fn caption_cues_in(published: &pm_kernel::Published) -> usize {
        crate::captions_panel::read(published).map_or(0, |doc| {
            doc.layers.iter().map(|layer| layer.cues.len()).sum()
        })
    }

    fn caption_cue_count(fixture: &RealControllerFixture, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .map_or(0, |published| caption_cues_in(published))
        })
    }

    fn make_dirty_with_solid(fixture: &RealControllerFixture, cx: &mut TestAppContext) -> String {
        assert!(send_integration(fixture, cx, "newSolid", vec![]));
        wait_for_controller(
            fixture,
            cx,
            "the solid layer never published",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published.dirty
                        && published
                            .snapshot
                            .layers(None)
                            .iter()
                            .any(|layer| layer.kind == "solid")
                })
            },
        );
        let layer = project_layers(fixture, cx)
            .into_iter()
            .find(|layer| layer.kind == "solid")
            .expect("solid layer");
        wait_for_controller(
            fixture,
            cx,
            "the new solid was never selected",
            |controller| {
                controller
                    .published
                    .as_ref()
                    .is_some_and(|published| published.selection.layers().contains(&layer.id))
            },
        );
        layer.id
    }

    fn close_dirty_project(
        fixture: &RealControllerFixture,
        cx: &mut TestAppContext,
        command: &str,
        answer: &str,
    ) {
        assert!(send_integration(fixture, cx, command, vec![]));
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn parity_open_new_project(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        assert!(send_integration(&fixture, cx, "newProject", vec![]));
        wait_for_controller(&fixture, cx, "newProject never opened", |controller| {
            controller.session.is_some() && controller.published.is_some()
        });
        cx.update(|cx| {
            assert!(!fixture.entity.read(cx).home_shown());
        });
    }

    #[gpui::test]
    fn parity_open_from_library(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("parity-library-source.pmv");
        write_fixture_project(&path, None);
        fixture.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "parity-open-library",
                    pm_kernel::session::SessionSource::File(path.clone()),
                    cx,
                )
                .unwrap();
            controller.compile_save().unwrap();
            controller.compile_close().unwrap();
        });
        assert!(send_integration(
            &fixture,
            cx,
            "openRecentProject:parity-open-library",
            vec![]
        ));
        wait_for_controller(
            &fixture,
            cx,
            "openRecentProject never opened the library project",
            |controller| {
                controller
                    .session
                    .as_ref()
                    .is_some_and(|session| session.project == "parity-open-library")
                    && controller.published.is_some()
            },
        );
    }

    #[gpui::test]
    fn parity_open_file_project(cx: &mut TestAppContext) {
        let fixture = real_controller_fixture(cx);
        let path = fixture.profile.join("parity-open-file.pmv");
        write_fixture_project(&path, None);
        let chosen = path.clone();
        assert!(send_integration(&fixture, cx, "open", vec![]));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
        wait_for_controller(&fixture, cx, "open never opened the file", |controller| {
            controller.path.as_deref() == Some(path.as_path()) && controller.published.is_some()
        });
    }

    #[gpui::test]
    fn parity_layer_edit_add_move_delete_and_undo_redo(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-layer-edit");
        fixture
            .entity
            .update(cx, |controller, cx| controller.tick_builtins(cx));
        let layer = make_dirty_with_solid(&fixture, cx);
        let len = project_layers(&fixture, cx).len();

        assert!(send_integration(&fixture, cx, "sendToBack", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "sendToBack never moved the selected layer",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| row.index == len - 1)
                })
            },
        );
        assert!(send_integration(&fixture, cx, "undo", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "undo never restored the layer order",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| row.index == 0)
                })
            },
        );
        assert!(send_integration(&fixture, cx, "redo", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "redo never moved the layer back",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| row.index == len - 1)
                })
            },
        );

        assert!(send_integration(&fixture, cx, "delete", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "delete never removed the layer",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    !published
                        .snapshot
                        .layers(None)
                        .iter()
                        .any(|row| row.id == layer)
                })
            },
        );
        assert!(send_integration(&fixture, cx, "undo", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "undo never restored the deleted layer",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .any(|row| row.id == layer)
                })
            },
        );
        assert!(send_integration(&fixture, cx, "redo", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "redo never deleted the layer again",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    !published
                        .snapshot
                        .layers(None)
                        .iter()
                        .any(|row| row.id == layer)
                })
            },
        );
    }

    #[gpui::test]
    fn parity_layer_plan_does_not_follow_a_replacement_project(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-layer-plan-source");
        assert!(send_integration(&fixture, cx, "newSolid", vec![]));
        fixture.entity.update(cx, |controller, cx| {
            controller.compile_close().unwrap();
            controller
                .compile_open(
                    "parity-layer-plan-replacement",
                    pm_kernel::session::SessionSource::New(crate::linux::project::new_project()),
                    cx,
                )
                .unwrap();
        });
        for _ in 0..50 {
            settle_kernel_events(&fixture, cx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !project_layers(&fixture, cx)
                .iter()
                .any(|row| row.kind == "solid"),
            "the pending layer plan wrote into the replacement project"
        );
    }

    #[gpui::test]
    fn parity_delete_honours_live_transition_selection(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-transition-delete");
        fixture
            .entity
            .update(cx, |controller, cx| controller.tick_builtins(cx));
        let layer = make_dirty_with_solid(&fixture, cx);
        let revision = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .published
                .as_ref()
                .unwrap()
                .revision()
        });
        assert!(send_integration(
            &fixture,
            cx,
            "addDefaultTransition",
            vec![]
        ));
        wait_for_controller(
            &fixture,
            cx,
            "the default transition never published",
            |controller| {
                controller
                    .published
                    .as_ref()
                    .is_some_and(|published| published.revision() > revision)
            },
        );
        let timeline = cx.update(|cx| fixture.entity.read(cx).builtins.timeline.clone().unwrap());
        timeline.update(cx, |timeline, cx| {
            timeline.set_transition_selection(Some((layer.clone(), "in".into())), cx);
        });
        assert!(send_integration(&fixture, cx, "delete", vec![]));
        for _ in 0..30 {
            settle_kernel_events(&fixture, cx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            project_layers(&fixture, cx)
                .iter()
                .any(|row| row.id == layer),
            "delete bypassed the live transition selection and removed the clip"
        );
    }

    #[gpui::test]
    fn parity_timeline_trim_split_and_move(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-timeline-edit");
        fixture
            .entity
            .update(cx, |controller, cx| controller.tick_builtins(cx));
        let layer = make_dirty_with_solid(&fixture, cx);

        seek_and_wait(&fixture, cx, 1.0);
        assert!(send_integration(&fixture, cx, "trimIn", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "trimIn never moved the layer In point",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| (row.in_time - 1.).abs() < 0.05)
                })
            },
        );

        seek_and_wait(&fixture, cx, 5.0);
        assert!(send_integration(&fixture, cx, "trimOut", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "trimOut never moved the layer Out point",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| (row.out_time - 5.).abs() < 0.05)
                })
            },
        );

        seek_and_wait(&fixture, cx, 2.0);
        assert!(send_integration(&fixture, cx, "moveLayerIn", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "moveLayerIn never moved the layer",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    published
                        .snapshot
                        .layers(None)
                        .iter()
                        .find(|row| row.id == layer)
                        .is_some_and(|row| (row.in_time - 2.).abs() < 0.05)
                })
            },
        );

        seek_and_wait(&fixture, cx, 3.0);
        assert!(send_integration(&fixture, cx, "split", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "split never produced two solid halves",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    let solids: Vec<_> = published
                        .snapshot
                        .layers(None)
                        .into_iter()
                        .filter(|row| row.kind == "solid")
                        .collect();
                    solids.len() == 2
                        && solids.iter().any(|row| {
                            (row.in_time - 2.).abs() < 0.05 && (row.out_time - 3.).abs() < 0.05
                        })
                        && solids.iter().any(|row| {
                            (row.in_time - 3.).abs() < 0.05 && (row.out_time - 6.).abs() < 0.05
                        })
                })
            },
        );
    }

    fn write_import_png(path: &std::path::Path) {
        image::RgbaImage::from_pixel(16, 16, image::Rgba([32, 144, 208, 255]))
            .save(path)
            .unwrap();
    }

    #[gpui::test]
    fn parity_import_media_image_and_video(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-media-import");
        let image = fixture.profile.join("pixel.png");
        let video = fixture.profile.join("broll.mp4");
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        write_import_png(&image);
        std::fs::copy(
            manifest.join("../aero-eval/data/fixtures/media/broll.mp4"),
            &video,
        )
        .unwrap();
        let before_layers = project_layers(&fixture, cx).len();
        let before_assets = asset_count(&fixture, cx);

        assert!(send_integration(&fixture, cx, "import", vec![]));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![image, video]));
        wait_for_controller(
            &fixture,
            cx,
            "the image and video admissions never published",
            |controller| {
                controller.published.as_ref().is_some_and(|published| {
                    let layers = published.snapshot.layers(None);
                    layers.iter().any(|row| row.kind == "image")
                        && layers.iter().any(|row| row.kind == "video")
                })
            },
        );
        assert_eq!(project_layers(&fixture, cx).len(), before_layers + 2);
        assert_eq!(asset_count(&fixture, cx), before_assets + 2);
    }

    #[gpui::test]
    fn save_as_switches_the_active_file_and_preserves_the_original(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "save-as");
        let original = fixture.profile.join("original.pmv");
        let copy = fixture.profile.join("copy.pmv");
        for path in [&original, &copy] {
            assert!(send_integration(&fixture, cx, "saveAs", vec![]));
            answer_save_prompt(&fixture, cx, path.clone());
            wait_for_controller(&fixture, cx, "save as", |c| c.path.as_ref() == Some(path));
            assert!(path.is_file());
        }
        assert!(original.is_file());
    }

    #[gpui::test]
    fn import_folder_and_sequence_commands_open_their_own_pickers(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "folder-and-sequence");
        let dir = fixture.profile.join("frames");
        std::fs::create_dir(&dir).unwrap();
        let frames = ["frame001.png", "frame002.png"].map(|name| {
            let file = dir.join(name);
            write_import_png(&file);
            file
        });
        let before = asset_count(&fixture, cx);
        assert!(send_integration(&fixture, cx, "importFolder", vec![]));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![dir]));
        wait_for_controller(&fixture, cx, "folder import", |c| {
            c.published.as_ref().and_then(|p| p.snapshot.root())
                .and_then(|root| root.get("assets"))
                .and_then(|a| a.to_value().as_object().map(|assets| assets.len()))
                .is_some_and(|count| count > before)
        });
        assert!(send_integration(&fixture, cx, "importSequence", vec![]));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(frames.to_vec()));
        wait_for_controller(&fixture, cx, "sequence options", |c| c.sequence_sheet.is_some());
    }

    #[gpui::test]
    fn parity_import_does_not_follow_a_replacement_project(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-import-source");
        let image = fixture.profile.join("pixel.png");
        write_import_png(&image);
        assert!(send_integration(&fixture, cx, "import", vec![]));
        assert!(cx.did_prompt_for_paths());
        fixture.entity.update(cx, |controller, cx| {
            controller.compile_close().unwrap();
            controller
                .compile_open(
                    "parity-import-replacement",
                    pm_kernel::session::SessionSource::New(crate::linux::project::new_project()),
                    cx,
                )
                .unwrap();
        });
        cx.simulate_path_prompt_response(move |_| Some(vec![image]));
        for _ in 0..50 {
            settle_kernel_events(&fixture, cx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !project_layers(&fixture, cx)
                .iter()
                .any(|row| row.kind == "image"),
            "the picker batch moved into the replacement project"
        );
    }

    #[gpui::test]
    fn parity_close_save_dont_save_and_cancel(cx: &mut TestAppContext) {
        let save = open_transport_fixture(cx, "parity-close-save");
        make_dirty_with_solid(&save, cx);
        close_dirty_project(&save, cx, "closeProject", "Save");
        wait_for_controller(&save, cx, "Save did not close the project", |controller| {
            controller.session.is_none() && !controller.close_pending
        });
        let save_path = save.profile.join("parity-close-save.pmv");
        save.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "parity-close-save",
                    pm_kernel::session::SessionSource::File(save_path.clone()),
                    cx,
                )
                .unwrap();
        });
        assert!(
            project_layers(&save, cx)
                .iter()
                .any(|layer| layer.kind == "solid"),
            "Save closed the project without persisting the solid"
        );

        let discard = open_transport_fixture(cx, "parity-close-discard");
        make_dirty_with_solid(&discard, cx);
        close_dirty_project(&discard, cx, "closeTab", "Don't Save");
        wait_for_controller(
            &discard,
            cx,
            "Don't Save did not close the project",
            |controller| controller.session.is_none() && !controller.close_pending,
        );
        let discard_path = discard.profile.join("parity-close-discard.pmv");
        discard.entity.update(cx, |controller, cx| {
            controller
                .compile_open(
                    "parity-close-discard",
                    pm_kernel::session::SessionSource::File(discard_path.clone()),
                    cx,
                )
                .unwrap();
        });
        assert!(
            !project_layers(&discard, cx)
                .iter()
                .any(|layer| layer.kind == "solid"),
            "Don't Save persisted the solid"
        );

        let cancel = open_transport_fixture(cx, "parity-close-cancel");
        make_dirty_with_solid(&cancel, cx);
        close_dirty_project(&cancel, cx, "closeTab", "Cancel");
        cx.run_until_parked();
        cx.update(|cx| {
            let controller = cancel.entity.read(cx);
            assert!(controller.session.is_some());
            assert!(!controller.close_pending);
            assert!(controller.published.as_ref().is_some_and(|p| p.dirty));
        });
    }

    #[gpui::test]
    fn parity_captions_add(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-captions-add");
        let before = caption_cue_count(&fixture, cx);
        assert!(send_integration(&fixture, cx, "addCaption", vec![]));
        wait_for_controller(&fixture, cx, "addCaption never added a cue", |controller| {
            controller
                .published
                .as_ref()
                .is_some_and(|published| caption_cues_in(published) > before)
        });
        assert!(caption_cue_count(&fixture, cx) > before);
    }

    #[gpui::test]
    fn parity_captions_import_srt(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-captions-import");
        let srt = fixture.profile.join("captions.srt");
        std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nImported caption\n").unwrap();
        let before = caption_cue_count(&fixture, cx);
        assert!(send_integration(&fixture, cx, "importCaptions", vec![]));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![srt]));
        wait_for_controller(
            &fixture,
            cx,
            "the SRT import never published",
            |controller| {
                controller
                    .published
                    .as_ref()
                    .is_some_and(|published| caption_cues_in(published) > before)
            },
        );
        assert!(caption_cue_count(&fixture, cx) > before);
        assert!(send_integration(&fixture, cx, "exportCaptions", vec![]));
        cx.update(|cx| assert!(fixture.integration.modal_active(cx)));
    }

    #[gpui::test]
    fn caption_picker_replies_never_import_into_a_replacement_project(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-captions-import-replaced");
        let srt = fixture.profile.join("late-captions.srt");
        std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nLate caption\n").unwrap();
        assert!(send_integration(&fixture, cx, "importCaptions", vec![]));
        assert!(cx.did_prompt_for_paths());
        let first_project =
            cx.update(|cx| fixture.entity.read(cx).session.clone().unwrap().project);
        let second_path = fixture.profile.join("caption-replacement.pmv");
        write_fixture_project_with_id(&second_path, "caption-replacement");
        fixture.entity.update(cx, |controller, cx| {
            controller.replace_project(crate::entry::Pending::File(second_path.clone()), cx);
        });
        wait_for_controller(
            &fixture,
            cx,
            "the replacement project never opened",
            |controller| {
                controller
                    .session
                    .as_ref()
                    .is_some_and(|session| session.project != first_project)
            },
        );
        let before = caption_cue_count(&fixture, cx);
        cx.simulate_path_prompt_response(move |_| Some(vec![srt]));
        for _ in 0..30 {
            settle_kernel_events(&fixture, cx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            caption_cue_count(&fixture, cx),
            before,
            "the stale caption picker reply imported into the replacement project"
        );
    }

    #[gpui::test]
    fn cancelled_export_pickers_leave_the_sheet_dismissible(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "compile-shell-export-failure");
        assert!(send_integration(&fixture, cx, "export", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "the export panel never became ready",
            |controller| {
                controller.builtins.ready.contains("export")
                    && controller.builtins.views.contains_key("export")
            },
        );
        let runtime = cx.update(|cx| {
            fixture
                .entity
                .read(cx)
                .builtins
                .runtime
                .clone()
                .expect("the export panel has no builtins runtime")
        });
        let mut typed_options = pm_promedia::export_panel::Options::new(1920, 1080, 30.);
        typed_options.range = "all".into();
        let options = serde_json::to_value(typed_options).unwrap();

        let choose = runtime
            .panel_command(
                "export",
                "export.destination.choose",
                &serde_json::json!({"options": options.clone()}),
            )
            .unwrap();
        finish_builtin_ticket(choose).unwrap();
        cancel_save_prompt(&fixture, cx);
        let mut choosing_cleared = false;
        let mut reset_error = String::new();
        for _ in 0..160 {
            settle_kernel_events(&fixture, cx);
            let reset = runtime
                .panel_command("export", "export.reset", &serde_json::Value::Null)
                .unwrap();
            match finish_builtin_ticket(reset) {
                Ok(_) => {
                    choosing_cleared = true;
                    break;
                }
                Err(error) => reset_error = error,
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let controller_message = cx.update(|cx| fixture.entity.read(cx).message.clone());
        assert!(
            choosing_cleared,
            "the cancelled destination chooser left destinationChoosing set: reset={reset_error} message={controller_message}"
        );

        let begin = runtime
            .panel_command(
                "export",
                "export.begin",
                &serde_json::json!({"options": options}),
            )
            .unwrap();
        finish_builtin_ticket(begin).unwrap();
        cancel_save_prompt(&fixture, cx);
        // A cancelled save panel is not a failure: the export releases its
        // reservation and the sheet returns to its idle form.
        wait_for_controller(
            &fixture,
            cx,
            "the cancelled export never released its reservation",
            |controller| controller.builtins.export_job.is_none(),
        );
        let mut resettable = false;
        for _ in 0..160 {
            settle_kernel_events(&fixture, cx);
            let reset = runtime
                .panel_command("export", "export.reset", &serde_json::Value::Null)
                .unwrap();
            if finish_builtin_ticket(reset).is_ok() {
                resettable = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            resettable,
            "the cancelled export left the sheet stuck outside its idle form"
        );
        let dismiss = runtime
            .panel_command("export", "export.dismiss", &serde_json::Value::Null)
            .unwrap();
        finish_builtin_ticket(dismiss).unwrap();
        wait_for_controller(
            &fixture,
            cx,
            "the export sheet never dismissed",
            |controller| controller.builtins.export_modal.is_none(),
        );
    }

    #[gpui::test]
    fn parity_export_immediate(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-export-immediate");
        install_fake_export_engine(&fixture, cx);
        assert!(send_integration(&fixture, cx, "export", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "the export panel never mounted",
            |controller| controller.builtins.views.contains_key("export"),
        );
        let runtime = cx.update(|cx| fixture.entity.read(cx).builtins.runtime.clone().unwrap());
        let after = export_task_sequence(&fixture, cx);
        let output = fixture.profile.join("immediate.mp4");
        let begin = runtime
            .panel_command(
                "export",
                "export.begin",
                &serde_json::json!({"options": export_options()}),
            )
            .unwrap();
        finish_builtin_ticket(begin).unwrap();
        answer_save_prompt(&fixture, cx, output.clone());
        let task = wait_for_export_completion(&fixture, cx, after, &output);
        assert_eq!(task.state, pm_promedia::tasks::TaskState::Completed);
        assert_eq!(task.completed, task.total);
        assert_eq!(std::fs::read(&output).unwrap(), b"protocol export");
        wait_for_controller(
            &fixture,
            cx,
            "the completed export reservation never released",
            |controller| controller.builtins.export_job.is_none(),
        );
    }

    #[gpui::test]
    fn parity_export_queued(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-export-queued");
        install_fake_export_engine(&fixture, cx);
        assert!(send_integration(&fixture, cx, "export", vec![]));
        wait_for_controller(
            &fixture,
            cx,
            "the export panel never mounted",
            |controller| controller.builtins.views.contains_key("export"),
        );
        let runtime = cx.update(|cx| fixture.entity.read(cx).builtins.runtime.clone().unwrap());
        let after = export_task_sequence(&fixture, cx);
        let output = fixture.profile.join("queued.mp4");
        let add = runtime
            .panel_command(
                "export",
                "export.queue.add",
                &serde_json::json!({"options": export_options()}),
            )
            .unwrap();
        finish_builtin_ticket(add).unwrap();
        answer_save_prompt(&fixture, cx, output.clone());
        wait_for_controller(
            &fixture,
            cx,
            "the queued export never left its picker reservation",
            |controller| controller.builtins.export_job.is_none(),
        );
        assert!(send_integration(&fixture, cx, "renderPending", vec![]));
        let task = wait_for_export_completion(&fixture, cx, after, &output);
        assert_eq!(task.state, pm_promedia::tasks::TaskState::Completed);
        assert_eq!(std::fs::read(&output).unwrap(), b"protocol export");
    }

    #[gpui::test]
    fn parity_render_cache_commands_reach_the_engine_cache(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-render-cache");
        wait_for_controller(&fixture, cx, "the viewer never opened", |controller| {
            controller.viewer.is_some()
        });
        assert!(send_integration(
            &fixture,
            cx,
            "viewer.keepRendered",
            vec![]
        ));
        for _ in 0..160 {
            settle_kernel_events(&fixture, cx);
            let message = cx.update(|cx| fixture.entity.read(cx).message.clone());
            if message == "Render the selection first, then keep it" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let message = cx.update(|cx| fixture.entity.read(cx).message.clone());
        assert_eq!(message, "Render the selection first, then keep it");
        assert!(send_integration(
            &fixture,
            cx,
            "viewer.deleteRendered",
            vec![]
        ));
        wait_for_controller(
            &fixture,
            cx,
            "Delete Rendered never answered from the engine cache",
            |controller| controller.message == "No rendered frames",
        );
        // Render Selection admits through the real controller and waits for
        // the viewer's first settled frame truthfully; no GPU is needed to
        // reach that wait.
        assert!(send_integration(
            &fixture,
            cx,
            "viewer.renderSelection",
            vec![]
        ));
        wait_for_controller(
            &fixture,
            cx,
            "Render Selection never reached its settled-frame wait",
            |controller| controller.message == "Reading the composition to render",
        );
    }

    #[gpui::test]
    fn parity_quit_with_a_blocked_close(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-quit-blocked-close");
        make_dirty_with_solid(&fixture, cx);
        assert!(send_integration(
            &fixture,
            cx,
            pm_shell::menu::QUIT_ACTION,
            vec![]
        ));
        cx.run_until_parked();
        let message = cx.update(|cx| fixture.entity.read(cx).message.clone());
        assert!(cx.has_pending_prompt(), "controller message: {message}");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(fixture.entity.read(cx).session.is_some());
            assert!(!crate::lifecycle::quitting(cx));
        });
        assert!(!pm_shell::session::quitting());
    }

    #[gpui::test]
    fn parity_quit_after_final_successful_close(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-quit-success");
        let before = crate::lifecycle::quit_requests();
        assert!(send_integration(
            &fixture,
            cx,
            pm_shell::menu::QUIT_ACTION,
            vec![]
        ));
        wait_for_controller(
            &fixture,
            cx,
            "the clean project never closed for quit",
            |controller| controller.session.is_none(),
        );
        let mut quit_requested = false;
        for _ in 0..80 {
            settle_kernel_events(&fixture, cx);
            quit_requested = crate::lifecycle::quit_requests() > before;
            if quit_requested {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            quit_requested,
            "the final successful close never quit the app"
        );
        cx.update(|cx| assert!(!crate::lifecycle::quitting(cx)));
        assert!(!pm_shell::session::quitting());
    }

    #[gpui::test]
    fn parity_second_instance_handoff(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "parity-second-instance");
        let path = fixture.profile.join("handoff.pmv");
        write_fixture_project(&path, None);
        let before = cx.update(|cx| cx.windows().len());
        fixture.entity.update(cx, |_, cx| {
            crate::entry::open_in_new_window(crate::entry::Pending::File(path), cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().len()) > before);
        let open_sessions = cx.update(|cx| {
            crate::entry::editors(cx)
                .iter()
                .filter(|editor| editor.read(cx).session.is_some())
                .count()
        });
        assert!(open_sessions >= 2, "handoff did not open its project");
    }

    #[gpui::test]
    fn a_forwarded_launch_reuses_its_open_project_window(cx: &mut TestAppContext) {
        let fixture = open_transport_fixture(cx, "forwarded-instance");
        let path = fixture.profile.join("forwarded-instance.pmv");
        cx.run_until_parked();
        let before = cx.update(|cx| cx.windows().len());
        cx.update(|cx| {
            crate::entry::route_forwarded_now(
                crate::linux::instance::Request {
                    path: Some(path),
                    activation_token: None,
                    deadline_ms: u64::MAX,
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), before);
    }
}
