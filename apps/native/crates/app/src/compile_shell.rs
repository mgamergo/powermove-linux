//! Internal Linux compile shell (non-shipping).
//!
//! This harness is deliberately not a second editor and never delegates to
//! `linux::Editor`. It is the smallest controller-accessor boundary the
//! converged desktop modules can compile against before the real
//! `session::Controller` closure exists: named commands in, status/panel data
//! out. The modules in [`inventory`] are portable code compiled by the
//! `linux-compile-shell` feature as compile evidence, not shipping UI.

use gpui::{AnyElement, App, Window};
use pm_shell::{Command, integration::Integration, layout::Rect};
use std::{cell::RefCell, rc::Rc};

/// Portable desktop modules compiled into this internal closure in C08.
pub fn inventory() -> &'static [&'static str] {
    &["frame_facts", "ghost", "rows"]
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
            "compile shell · {} · rows inline ≤ {}",
            playback,
            crate::rows::INLINE_LAYERS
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
    use gpui::{EmptyView, TestAppContext};

    #[test]
    fn inventory_names_only_modules_that_compile_without_controller_glue() {
        assert_eq!(inventory(), ["frame_facts", "ghost", "rows"]);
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
}
