//! Native kernel-backed panels shared with the macOS session shell.
use super::Editor;
use crate::{
    mixer_panel::{ChannelTap, MixerLevels, MixerPanelController},
    notes_panel::NotesPanelController,
    panel_library::{LibraryFacts, linux_library::PanelLibraryController},
    perf_panel::{PerfFacts, PerfPanelController},
    scopes_panel::ScopesPanelController,
    shader_panel::ShaderPanelController,
    takes_panel::TakesPanelController,
};
use gpui::{AnyElement, Context, Window};
use pm_kernel::{KernelHandle, Published};
use std::{path::PathBuf, sync::Arc};

impl NotesPanelController for Editor {
    fn notes_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn notes_published(&self) -> Option<Arc<Published>> {
        self.published.clone()
    }

    fn notes_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn notes_state(&mut self) -> &mut crate::notes_panel::State {
        &mut self.notes
    }
}

impl PerfPanelController for Editor {
    fn perf_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn perf_project_open(&self) -> bool {
        self.session.is_some()
    }

    fn perf_state(&mut self) -> &mut crate::perf_panel::State {
        &mut self.perf
    }

    fn perf_facts(&self) -> PerfFacts {
        let playing = self
            .viewer_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.status().playing);
        let layers = self
            .published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .map(|root| pm_kernel::model::list_layers(root, None).len() as u64)
            .unwrap_or(0);
        let scoped =
            self.perf_measurement.is_some() && self.perf_measurement == self.perf_measurement_key();
        PerfFacts {
            playing,
            presented: if scoped { self.perf_presented } else { 0 },
            frame_ms: if scoped { self.perf_frame_ms } else { None },
            layers,
            keyframes: None,
        }
    }
}

impl TakesPanelController for Editor {
    fn takes_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn takes_published(&self) -> Option<Arc<Published>> {
        self.published.clone()
    }

    fn takes_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn takes_state(&mut self) -> &mut crate::takes_panel::State {
        &mut self.takes
    }

    fn takes_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message(message, cx);
    }

    fn takes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(host) = &self.panels.host {
            host.borrow().context_menu(entries, x, y);
        }
        cx.notify();
    }
}

impl MixerPanelController for Editor {
    fn mixer_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn mixer_session_project(&self) -> Option<String> {
        self.session.as_ref().map(|session| session.project.clone())
    }

    fn mixer_published(&self) -> Option<Arc<Published>> {
        self.published.clone()
    }

    fn mixer_time(&self) -> f64 {
        self.time
    }

    fn mixer_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn mixer_state(&mut self) -> &mut crate::mixer_panel::State {
        &mut self.mixer
    }

    fn mixer_levels(&self) -> Option<MixerLevels> {
        let tap = |levels: &[pm_audio::meter::Level]| ChannelTap {
            peak: levels.iter().map(|level| level.peak).collect(),
            rms: levels.iter().map(|level| level.rms).collect(),
        };
        self.audio.meters().map(|meters| MixerLevels {
            master: tap(&meters.master),
            strips: meters
                .strips
                .iter()
                .map(|(id, levels)| (id.clone(), tap(levels)))
                .collect(),
        })
    }

    fn mixer_playing(&self) -> bool {
        self.viewer_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.status().playing)
    }

    fn mixer_monitor_solo(&mut self, heard: Vec<String>) {
        let Some(published) = &self.published else {
            return;
        };
        self.audio.set_monitor_solo(
            heard,
            pm_engine_service::linux_audio::AudioScope::new(&published.snapshot),
        );
    }

    fn mixer_gain_preview(&mut self, preview: pm_engine_service::audio::GainPreview) {
        use pm_engine_service::audio::GainPreview;
        match preview {
            GainPreview::Sample {
                base_revision,
                commands,
                ..
            } => {
                let Some(published) = &self.published else {
                    return;
                };
                if base_revision.is_some_and(|base| base != published.revision()) {
                    return;
                }
                let mut preview = (*published.snapshot.document).clone();
                for command in commands {
                    let Some(root) = preview.root() else {
                        return;
                    };
                    let Ok(ops) = command.plan(root, pm_kernel::Origin::Interface) else {
                        return;
                    };
                    if preview.apply_ops(&ops).is_err() {
                        return;
                    }
                }
                self.audio.preview_levels(
                    Arc::new(preview),
                    pm_engine_service::linux_audio::AudioScope::new(&published.snapshot),
                );
            }
            GainPreview::Finish { revision, .. } => {
                // A committed gesture ends when the kernel publication replaces
                // the playing project. Only a refused write restores the last
                // committed document explicitly.
                if revision.is_none()
                    && let Some(published) = &self.published
                {
                    self.audio.preview_levels(
                        published.snapshot.document.clone(),
                        pm_engine_service::linux_audio::AudioScope::new(&published.snapshot),
                    );
                }
            }
        }
    }

    fn mixer_select_layer(&mut self, id: String, cx: &mut Context<Self>) {
        self.select(id, false, cx);
    }

    fn mixer_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message(message, cx);
    }
}

impl PanelLibraryController for Editor {
    fn library_facts(&self) -> LibraryFacts {
        use std::collections::{BTreeMap, BTreeSet};
        let store = self.workspace_store();
        let mut contributed = vec![("panel-library".to_owned(), "Panel Library".to_owned())];
        let remembered: std::collections::HashMap<String, String> =
            crate::panel_titles::remembered_titles(&self.profile)
                .into_iter()
                .collect();
        let known = |id: &str| pm_shell::layout::PANELS.contains(&id) || id == "panel-library";
        let mut placed = BTreeSet::new();
        let mut generated = BTreeSet::new();
        let records: Vec<_> = store
            .project
            .iter()
            .chain(store.offered())
            .cloned()
            .collect();
        for record in &records {
            for (id, _) in pm_shell::workspace::generated(record) {
                generated.insert(id);
            }
            for id in pm_shell::workspace::layout(record).open_panels() {
                placed.insert(id.to_owned());
            }
        }
        for id in &placed {
            if known(id) || generated.contains(id) {
                continue;
            }
            if !contributed.iter().any(|(c, _)| c == id) {
                let title = remembered.get(id).cloned().unwrap_or_else(|| id.clone());
                contributed.push((id.clone(), title));
            }
        }
        // A remembered extension panel is evidence the project once had it;
        // it stays listed (as unavailable) even when no saved layout holds it.
        for (id, title) in &remembered {
            if known(id) || generated.contains(id) {
                continue;
            }
            if !contributed.iter().any(|(c, _)| c == id) {
                contributed.push((id.clone(), title.clone()));
            }
        }
        let mut unavailable = BTreeMap::new();
        let candidates: Vec<String> = pm_shell::layout::PANELS
            .iter()
            .map(|id| id.to_string())
            .chain(contributed.iter().map(|(id, _)| id.clone()))
            .chain(generated.iter().cloned())
            .collect();
        for id in candidates {
            if let Some(reason) = crate::panel_library::linux_library::unavailable_reason(&id) {
                unavailable.insert(id, reason);
            }
        }
        LibraryFacts {
            store,
            contributed,
            store_panels: Default::default(),
            extra_builtins: ["panel-library".to_owned()].into_iter().collect(),
            unavailable,
        }
    }

    fn library_shell(&self) -> Option<gpui::WeakEntity<pm_shell::view::Editor>> {
        self.shell.clone()
    }

    fn library_state(&mut self) -> &mut crate::panel_library::linux_library::State {
        &mut self.library
    }

    fn library_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn library_preview_seed(&self) -> Option<(KernelHandle, Option<String>, PathBuf)> {
        let project = self.session.as_ref().map(|session| session.project.clone());
        let dir = self.profile.join("media-cache").join("panel-covers-v1");
        Some((self.kernel.clone(), project, dir))
    }

    fn library_shell_command(&mut self, command: String, cx: &mut Context<Self>) {
        if let Some(host) = &self.panels.host {
            host.borrow().send_command(&command, vec![]);
        }
        cx.notify();
    }
}

impl ScopesPanelController for Editor {
    fn scopes_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn scopes_project_hdr(&self) -> bool {
        self.published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .is_some_and(|root| pm_kernel::model::project_output(root).hdr())
    }

    fn scopes_document(&self) -> Option<u64> {
        self.published
            .as_ref()
            .map(|published| published.snapshot.doc_id)
    }

    fn scopes_depth8(&self) -> bool {
        self.published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .and_then(|root| root.get("colorDepth"))
            .is_some_and(|depth| depth.to_value().as_f64() == Some(8.))
    }

    fn scopes_runtime(&self) -> Option<Arc<dyn pm_engine_service::runtime::ViewerRuntime>> {
        self.viewer_runtime.clone()
    }

    fn scopes_state(&mut self) -> &mut crate::scopes_panel::State {
        &mut self.scopes
    }

    fn scopes_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message(message, cx);
    }

    fn scopes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(host) = &self.panels.host {
            host.borrow().context_menu(entries, x, y);
        }
        cx.notify();
    }

    fn scopes_request_preview(&mut self, cx: &mut Context<Self>) {
        self.request_preview(cx);
    }
}

impl ShaderPanelController for Editor {
    fn shader_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn shader_project(&self) -> Option<String> {
        self.session.as_ref().map(|session| session.project.clone())
    }

    fn shader_published(&self) -> Option<Arc<Published>> {
        self.published.clone()
    }

    fn shader_time(&self) -> f64 {
        self.time
    }

    fn shader_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn shader_state(&mut self) -> &mut crate::shader_panel::State {
        &mut self.shader
    }

    fn shader_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message(message, cx);
    }

    fn shader_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(host) = &self.panels.host {
            host.borrow().context_menu(entries, x, y);
        }
        cx.notify();
    }

    fn shader_transact(
        &mut self,
        label: &str,
        commands: Vec<pm_kernel::Command>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else { return };
        let revision = self
            .published
            .as_ref()
            .map(|published| published.revision());
        let call = pm_kernel::Call::Transact {
            label: Some(label.into()),
            expected_revision: revision,
            body: pm_kernel::WriteBody::Commands(commands),
        };
        let pending = self.kernel.call(
            &session.project,
            pm_kernel::Request::new(pm_kernel::Caller::native(), call),
        );
        let failure_label = format!("Couldn’t {}", label.to_lowercase());
        cx.spawn(async move |this, cx| {
            let result = pending.await;
            let _ = this.update(cx, |editor, cx| {
                match result {
                    Some(Ok(ack)) if !matches!(ack.reply, pm_kernel::Reply::Throw(_)) => {
                        then(editor, cx);
                    }
                    Some(Ok(ack)) => {
                        if let pm_kernel::Reply::Throw(error) = ack.reply {
                            editor.failure("Shader Lab", error.to_string(), cx);
                        }
                    }
                    _ => editor.failure("Shader Lab", failure_label, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Editor {
    pub(super) fn notes_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::notes_panel::panel(self, id, bounds, window, cx)
    }

    pub(super) fn perf_panel(&mut self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        crate::perf_panel::panel(self, id, cx)
    }

    pub(super) fn takes_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::takes_panel::panel(self, id, bounds, cx)
    }

    pub(super) fn mixer_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::mixer_panel::panel(self, id, bounds, cx)
    }

    pub(super) fn shader_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::shader_panel::panel(self, id, bounds, window, cx)
    }

    pub(super) fn panel_library_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::panel_library::linux_library::panel(self, id, bounds, window, cx)
    }

    pub(super) fn scopes_panel(&mut self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        crate::scopes_panel::panel(self, id, cx)
    }

    pub(super) fn scopes_header(&mut self, cx: &mut Context<Self>) -> AnyElement {
        crate::scopes_panel::header(self, cx)
    }

    pub(super) fn scopes_command(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        crate::scopes_panel::command(self, name, cx)
    }

    pub(super) fn mixer_toggle_mute(&mut self, id: &str, cx: &mut Context<Self>) {
        MixerPanelController::mixer_toggle_mute(self, id, cx);
    }

    pub(super) fn mixer_cancel_gesture(&mut self, cx: &mut Context<Self>) -> bool {
        MixerPanelController::mixer_cancel(self, cx)
    }

    pub(super) fn mixer_toggle_solo(&mut self, id: &str, cx: &mut Context<Self>) {
        let valid = MixerPanelController::mixer_strips(self)
            .is_some_and(|(strips, _)| strips.iter().any(|strip| strip.id == id));
        if valid {
            MixerPanelController::mixer_toggle_solo(self, id, cx);
        }
    }

    pub(super) fn mixer_reset_level(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        MixerPanelController::mixer_reset_level(self, id, cx);
    }

    pub(super) fn save_take(&mut self, cx: &mut Context<Self>) {
        self.save_take_action(cx);
    }

    pub(super) fn restore_take(&mut self, id: &str, cx: &mut Context<Self>) {
        self.restore_take_action(id, cx);
    }

    pub(super) fn delete_take(&mut self, id: &str, cx: &mut Context<Self>) {
        self.delete_take_action(id, cx);
    }
}
