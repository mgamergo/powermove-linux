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
#[cfg(target_os = "linux")]
#[path = "linux_compile/v4_native.rs"]
mod v4_native;
#[cfg(target_os = "linux")]
mod v4_quote;
#[cfg(target_os = "linux")]
mod v4_view;
#[cfg(all(test, target_os = "linux"))]
#[path = "v4_test_host.rs"]
mod v4_view_tests;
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

#[cfg(target_os = "linux")]
mod access;
#[cfg(target_os = "linux")]
mod action_toast;
#[cfg(target_os = "linux")]
mod after_open;
#[cfg(target_os = "linux")]
mod agent_coedit;
#[cfg(target_os = "linux")]
mod agent_speech;
#[cfg(target_os = "linux")]
#[path = "linux_compile/alert.rs"]
mod alert;
#[cfg(target_os = "linux")]
#[path = "linux_compile/agents.rs"]
mod compile_agents;
#[cfg(target_os = "linux")]
#[path = "linux/key_prompt.rs"]
mod compile_key_prompt;
#[cfg(target_os = "linux")]
mod appearance;
#[cfg(target_os = "linux")]
#[path = "builtins_linux.rs"]
mod builtins;
#[cfg(target_os = "linux")]
mod captions_generate;
#[cfg(target_os = "linux")]
mod cloud_media;
#[cfg(target_os = "linux")]
#[path = "linux_compile/colour.rs"]
mod colour;
#[cfg(all(test, target_os = "linux"))]
mod compile_shell;
#[cfg(target_os = "linux")]
#[path = "linux_compile/composition_sheet.rs"]
mod composition_sheet;
#[cfg(target_os = "linux")]
#[path = "linux_compile/agent_ops.rs"]
mod compile_agent_ops;
#[cfg(target_os = "linux")]
#[path = "linux_compile/interpret_sheet.rs"]
mod interpret_sheet;
#[cfg(target_os = "linux")]
#[path = "linux_compile/clipboard.rs"]
mod compile_clipboard;
#[cfg(target_os = "linux")]
#[path = "linux_compile/canvas_text.rs"]
mod compile_canvas_text;
#[cfg(target_os = "linux")]
#[path = "linux_compile/editing_sheets.rs"]
mod editing_sheets;
#[cfg(target_os = "linux")]
#[path = "linux_compile/application_panels.rs"]
mod application_panels;
#[cfg(target_os = "linux")]
#[path = "linux_compile/agent_clients.rs"]
mod compile_agent_clients;
#[cfg(target_os = "linux")]
#[path = "linux_compile/settings.rs"]
mod compile_settings;
#[cfg(target_os = "linux")]
mod diag;
#[cfg(target_os = "linux")]
mod document_paths;
#[cfg(target_os = "linux")]
#[path = "linux_compile/entry.rs"]
mod entry;
#[cfg(target_os = "linux")]
mod error_log;
#[cfg(target_os = "linux")]
mod export_coordinator;
#[cfg(target_os = "linux")]
#[path = "linux_compile/extensions.rs"]
mod extensions;
#[cfg(target_os = "linux")]
#[path = "linux_compile/first_run.rs"]
mod first_run;
#[cfg(target_os = "linux")]
mod first_run_plan;
#[cfg(target_os = "linux")]
mod frame_facts;
#[cfg(target_os = "linux")]
mod generated_panel;
#[cfg(target_os = "linux")]
mod ghost;
#[cfg(target_os = "linux")]
mod infinite_drag;
#[cfg(target_os = "linux")]
mod interaction_work;
#[cfg(target_os = "linux")]
use surfaces::library as library_surface;
#[cfg(target_os = "linux")]
#[path = "lifecycle_linux.rs"]
mod lifecycle;
#[cfg(target_os = "linux")]
mod linked_sync;
#[cfg(target_os = "linux")]
mod media;
#[cfg(target_os = "linux")]
mod media_refresh;
#[cfg(target_os = "linux")]
mod media_thumbs;
#[cfg(target_os = "linux")]
mod notifications;
#[cfg(target_os = "linux")]
mod pages;
#[cfg(target_os = "linux")]
mod panels;
mod platform;
#[cfg(target_os = "linux")]
mod play_range;
#[cfg(target_os = "linux")]
mod poster;
#[cfg(target_os = "linux")]
mod pro_media;
#[cfg(target_os = "linux")]
mod storage;
#[cfg(target_os = "linux")]
#[path = "linux_compile/project_extensions.rs"]
mod project_extensions;
#[cfg(target_os = "linux")]
#[path = "linux_compile/project_library.rs"]
mod project_library;
mod project_library_shared;
#[cfg(target_os = "linux")]
#[path = "linux_compile/raster_overrides.rs"]
mod raster_overrides;
#[cfg(target_os = "linux")]
mod recent_work;
#[cfg(target_os = "linux")]
mod region_attach;
#[cfg(target_os = "linux")]
mod render_frames;
#[cfg(target_os = "linux")]
mod rows;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
#[path = "settings_window/model.rs"]
mod settings_model;
mod shortcuts;
#[cfg(target_os = "linux")]
mod shuttle;
#[cfg(target_os = "linux")]
mod skimming;
#[cfg(target_os = "linux")]
#[path = "linux_compile/store_window.rs"]
mod store_window;
#[cfg(target_os = "linux")]
#[path = "linux_compile/studio_panes.rs"]
mod studio_panes;
#[cfg(target_os = "linux")]
#[path = "surface_routes_linux.rs"]
mod surface_routes;
#[cfg(target_os = "linux")]
mod svg_source;
#[cfg(target_os = "linux")]
mod tasks_window;
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
mod figma_paste;
#[cfg(target_os = "linux")]
mod vector_panels;
mod vector_thumbnail;
mod version;
#[cfg(target_os = "linux")]
#[path = "viewer2_linux.rs"]
mod viewer2;
#[cfg(target_os = "linux")]
mod waveforms;
#[cfg(target_os = "linux")]
mod workspaces;

#[cfg(target_os = "macos")]
include!("desktop_modules.rs");

#[cfg(target_os = "macos")]
include!("main_macos.rs");

#[cfg(target_os = "linux")]
#[path = "surfaces/dialogs.rs"]
mod dialogs;
#[cfg(target_os = "linux")]
mod effect_lab;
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
    entry::run()
}

mod backdrop;
mod first_run_mash;
mod captions_seen;
mod verified;
mod intent;
mod insets;
mod cut_review;
mod see_changes;
mod transcript_panel;
mod looks;
mod headless_input;
mod listen;
mod audio_fixes;
mod audio_graph;
mod dialogue;
mod transcripts;
mod v4_draw;
#[cfg(target_os = "linux")]
mod panel_bridge;
#[cfg(target_os = "linux")]
#[path = "linux/cloud.rs"]
mod cloud;
#[cfg(target_os = "linux")]
mod cloud_human;
