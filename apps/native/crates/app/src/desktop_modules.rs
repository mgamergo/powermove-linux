// Shared modules use one declaration even when the platforms have different hosts.
mod access;
mod action_toast;
mod after_open;
mod agent_changes;
mod agent_coedit;
mod agent_commands;
mod agent_speech;
#[cfg_attr(target_os = "linux", path = "linux_compile/alert.rs")]
mod alert;
mod appearance;
#[cfg_attr(target_os = "linux", path = "builtins_linux.rs")]
mod builtins;
mod captions_generate;
#[cfg_attr(target_os = "linux", path = "linux/cloud.rs")]
mod cloud;
mod cloud_human;
mod cloud_media;
mod code_highlight;
#[cfg_attr(target_os = "linux", path = "linux_compile/colour.rs")]
mod colour;
mod colour_model;
mod colour_picker;
mod comment_attach;
mod comment_controls;
#[cfg_attr(target_os = "linux", path = "linux_compile/comment_recording.rs")]
mod comment_recording;
mod comments;
mod diag;
#[path = "surfaces/dialogs.rs"]
mod dialogs;
mod document_paths;
mod effect_lab;
#[cfg_attr(target_os = "linux", path = "linux_compile/entry.rs")]
mod entry;
mod error_log;
mod export_coordinator;
#[cfg_attr(target_os = "linux", path = "linux_compile/extensions.rs")]
mod extensions;
mod figma_paste;
#[cfg_attr(target_os = "linux", path = "linux_compile/first_run.rs")]
mod first_run;
mod first_run_plan;
mod frame_facts;
mod generated_panel;
mod ghost;
mod gizmo;
mod gizmo_layer;
mod infinite_drag;
mod interaction_work;
mod interface_motion;
#[cfg_attr(target_os = "linux", path = "linux_compile/interpret_sheet.rs")]
mod interpret_sheet;
#[cfg_attr(target_os = "linux", allow(dead_code, unused_imports))]
mod layer_commands;
#[cfg_attr(target_os = "linux", path = "lifecycle_linux.rs")]
mod lifecycle;
mod linked_sync;
mod mcp;
mod media;
mod media_import;
mod media_refresh;
mod media_sequence;
mod media_thumbs;
mod mixer_panel;
mod new_from_media;
mod notes_panel;
mod notifications;
mod pages;
mod panel_bridge;
mod panel_library;
mod panel_library_preview;
mod panel_titles;
mod panels;
mod perf_panel;
mod play_range;
mod poster;
mod pro_media;
#[cfg_attr(target_os = "linux", path = "linux_compile/project_extensions.rs")]
mod project_extensions;
#[cfg_attr(target_os = "linux", path = "linux_compile/project_library.rs")]
mod project_library;
mod project_notes;
#[cfg_attr(target_os = "linux", path = "linux_compile/raster_overrides.rs")]
mod raster_overrides;
mod recent_work;
mod render_frames;
mod render_queue;
mod rows;
mod session;
mod shader_panel;
mod shape_tool;
mod shots;
mod shuttle;
mod skimming;
mod spring_graph;
mod storage;
mod store_button;
#[cfg_attr(target_os = "linux", path = "linux_compile/store_window.rs")]
mod store_window;
#[cfg_attr(target_os = "linux", path = "linux_compile/studio_panes.rs")]
mod studio_panes;
#[cfg_attr(target_os = "linux", path = "surface_routes_linux.rs")]
mod surface_routes;
mod surfaces;
mod svg_drop;
mod svg_source;
#[cfg(test)]
mod takes_notes_tests;
mod takes_panel;
mod tasks_window;
mod telemetry;
mod text_host;
mod timeline_surface;
mod transcription;
mod transitions;
mod user_mcp;
#[cfg_attr(target_os = "linux", path = "linux_compile/v4_native.rs")]
mod v4_native;
mod v4_quote;
mod v4_view;
#[cfg(test)]
#[cfg_attr(target_os = "linux", path = "v4_test_host.rs")]
mod v4_view_tests;
mod vector_panels;
#[cfg_attr(target_os = "linux", path = "viewer2_linux.rs")]
mod viewer2;
mod waveforms;
mod workspaces;
