#![cfg_attr(test, recursion_limit = "256")]

mod audio_fixes;
mod audio_graph;
mod backdrop;
mod bootstrap;
mod captions_panel;
mod captions_seen;
mod colour_ops;
mod command_matrix;
mod cut_review;
mod dialogue;
mod headless_input;
mod insets;
mod intent;
mod layer_placement;
mod listen;
mod looks;
mod platform;
mod project_actions;
mod project_library_shared;
mod seams;
mod see_changes;
mod shortcuts;
mod timecode;
mod transcript_panel;
mod transcripts;
mod v4_compile;
mod v4_control;
mod v4_draw;
mod v4_menu;
mod vector_thumbnail;
mod verified;
mod version;
mod viewer_model;

#[cfg(any(target_os = "linux", target_os = "macos"))]
include!("desktop_modules.rs");

#[cfg(target_os = "macos")]
include!("macos_modules.rs");
#[cfg(target_os = "macos")]
include!("main_macos.rs");

#[cfg(target_os = "linux")]
include!("linux_modules.rs");
#[cfg(target_os = "linux")]
pub(crate) fn node_string(node: &pm_model::Node) -> Option<&str> {
    node.as_str()
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    entry::run()
}
