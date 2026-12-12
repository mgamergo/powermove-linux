#![cfg_attr(test, recursion_limit = "256")]

#[cfg(target_os = "linux")]
mod agent_commands;
mod bootstrap;
mod captions_panel;
#[cfg(target_os = "linux")]
mod colour_model;
mod colour_ops;
#[cfg(target_os = "linux")]
mod colour_picker;
mod command_matrix;
#[cfg(target_os = "linux")]
mod gizmo;
#[cfg(target_os = "linux")]
mod gizmo_layer;
#[cfg(target_os = "linux")]
#[allow(dead_code, unused_imports)]
mod layer_commands;
mod layer_placement;
#[cfg(target_os = "linux")]
mod linux_output;
#[cfg(target_os = "linux")]
mod media_import;
#[cfg(target_os = "linux")]
mod media_sequence;
#[cfg(target_os = "linux")]
mod notes_panel;
#[cfg(target_os = "linux")]
mod panel_library;
#[cfg(target_os = "linux")]
mod panel_library_preview;
#[cfg(target_os = "linux")]
mod panel_titles;
#[cfg(target_os = "linux")]
mod perf_panel;
mod project_actions;
mod seams;
#[cfg(target_os = "linux")]
mod scopes_panel;
#[cfg(target_os = "linux")]
mod shader_panel;
#[cfg(target_os = "linux")]
mod shape_tool;
#[cfg(target_os = "linux")]
mod svg_drop;
#[cfg(all(test, target_os = "linux"))]
mod takes_notes_tests;
#[cfg(target_os = "linux")]
mod takes_panel;
mod v4_compile;
mod v4_control;
mod v4_menu;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/v4_native.rs"]
mod v4_native;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod v4_quote;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod v4_view;
mod viewer_model;

#[cfg(target_os = "linux")]
fn node_number(node: &pm_model::Node) -> Option<f64> {
    node.to_value().as_f64()
}

#[cfg(target_os = "linux")]
fn node_string(node: &pm_model::Node) -> Option<&str> {
    match node.kind() {
        pm_model::NodeKind::String(value) => value.as_str(),
        _ => None,
    }
}

#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod access;
#[cfg(target_os = "linux")]
mod action_toast;
#[cfg(target_os = "linux")]
mod after_open;
#[cfg(target_os = "linux")]
mod agent_coedit;
#[cfg(target_os = "linux")]
mod agent_speech;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/alert.rs"]
mod alert;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/agents.rs"]
mod compile_agents;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux/key_prompt.rs"]
mod compile_key_prompt;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod appearance;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "builtins_linux.rs"]
mod builtins;
#[cfg(target_os = "linux")]
mod captions_generate;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod cloud_media;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/colour.rs"]
mod colour;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod compile_shell;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/composition_sheet.rs"]
mod composition_sheet;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/agent_ops.rs"]
mod compile_agent_ops;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/interpret_sheet.rs"]
mod interpret_sheet;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/clipboard.rs"]
mod compile_clipboard;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/canvas_text.rs"]
mod compile_canvas_text;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/editing_sheets.rs"]
mod editing_sheets;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/application_panels.rs"]
mod application_panels;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/agent_clients.rs"]
mod compile_agent_clients;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/settings.rs"]
mod compile_settings;
#[cfg(target_os = "linux")]
mod diag;
#[cfg(target_os = "linux")]
mod document_paths;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/entry.rs"]
mod entry;
#[cfg(target_os = "linux")]
mod error_log;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod export_coordinator;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/extensions.rs"]
mod extensions;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/first_run.rs"]
mod first_run;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod first_run_plan;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod frame_facts;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod generated_panel;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod ghost;
#[cfg(target_os = "linux")]
mod infinite_drag;
#[cfg(target_os = "linux")]
mod interaction_work;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/library_surface.rs"]
mod library_surface;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "lifecycle_linux.rs"]
mod lifecycle;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/linked_sync.rs"]
mod linked_sync;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod media;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod media_refresh;
#[cfg(target_os = "linux")]
mod media_thumbs;
#[cfg(target_os = "linux")]
mod notifications;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod pages;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod panels;
mod platform;
#[cfg(target_os = "linux")]
mod play_range;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/poster.rs"]
mod poster;
#[cfg(target_os = "linux")]
mod pro_media;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/project_extensions.rs"]
mod project_extensions;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/project_library.rs"]
mod project_library;
mod project_library_shared;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/raster_overrides.rs"]
mod raster_overrides;
#[cfg(target_os = "linux")]
mod recent_work;
#[cfg(target_os = "linux")]
mod region_attach;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod render_frames;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod rows;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod session;
#[cfg(target_os = "linux")]
#[path = "settings_window/model.rs"]
mod settings_model;
mod shortcuts;
#[cfg(target_os = "linux")]
mod shuttle;
#[cfg(target_os = "linux")]
mod skimming;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/store_window.rs"]
mod store_window;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/studio_panes.rs"]
mod studio_panes;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "surface_routes_linux.rs"]
mod surface_routes;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/svg_source.rs"]
mod svg_source;
#[cfg(target_os = "linux")]
mod tasks_window;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "linux_compile/telemetry.rs"]
mod telemetry;
#[cfg(target_os = "linux")]
mod text_host;
mod timecode;
#[cfg(target_os = "linux")]
mod timeline_surface;
#[cfg(target_os = "linux")]
mod transcription;
#[cfg(target_os = "linux")]
mod transitions;
mod vector_thumbnail;
mod version;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
#[path = "viewer2_linux.rs"]
mod viewer2;
#[cfg(target_os = "linux")]
mod waveforms;
#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
mod workspaces;

#[cfg(target_os = "macos")]
include!("desktop_modules.rs");

#[cfg(target_os = "macos")]
include!("main_macos.rs");

#[cfg(target_os = "linux")]
#[path = "surfaces/dialogs.rs"]
mod dialogs;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod mcp;
#[cfg(target_os = "linux")]
mod mixer_panel;
#[cfg(target_os = "linux")]
mod render_queue;
#[cfg(target_os = "linux")]
mod surfaces;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    #[cfg(feature = "linux-compile-shell")]
    {
        entry::run()
    }
    #[cfg(not(feature = "linux-compile-shell"))]
    {
        linux::entry::run()
    }
}
