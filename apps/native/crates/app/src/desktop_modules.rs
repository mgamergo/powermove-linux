mod action_toast;
mod access;
#[cfg(test)]
#[path = "../../../vendor/gpui-ce/crates/gpui_macos/src/native_text_selection.rs"]
mod native_text_selection;
mod after_open;
mod agent_coedit;
mod agent_clients;
mod alert;
mod appearance;
mod builtins;
mod tabs;
#[cfg(test)]
mod builtins_tests;
mod cloud;
mod cloud_human;
mod cloud_media;
#[cfg(test)]
mod cloud_tests;
mod colour;
mod colour_panel;
mod colour_model;
mod colour_picker;
mod diag;
#[path = "surfaces/dialogs.rs"]
mod dialogs;
mod entry;
mod effect_lab;
mod error_log;
mod export_coordinator;
mod render_queue;
mod expression_sheet;
mod extension_authoring;
mod extension_history;
mod extension_template;
mod extension_transfer;
mod extension_vars;
mod ext_capabilities;
mod extensions;
mod figma_paste;
mod file_coordination;
mod first_run_plan;
mod first_run;
mod star_nudge;
mod fork_auto_rebase;
mod sign_in;
mod first_run_stage;
// Development builds only (it draws with `pm_shell::capture_app`); the
// stage tests run in them.
#[cfg(debug_assertions)]
mod stage_capture;
mod generated_panel;
mod gizmo;
mod gizmo_layer;
#[cfg(all(test, target_os = "macos"))]
mod gpui_memory_tests;
mod infinite_drag;
mod interpret_sheet;
mod interaction_work;
mod keyframe_sheets;
mod poster;

mod agent_commands;
mod agent_speech;
mod captions_generate;
#[cfg(test)]
mod gizmo_tests;
mod layer_commands;
mod frame_facts;
#[path = "surfaces/library.rs"]
mod library_surface;
mod lifecycle;
mod mcp;
mod mcp_extensions;
mod mcp_services;
mod media;
mod media_import;
mod transitions;
mod svg_drop;
mod svg_source;
mod media_refresh;
mod linked_sync;
mod media_thumbs;
mod quick_look;
mod media_sequence;
#[cfg(debug_assertions)]
mod memory_review;
mod migration_report;
mod mixer_panel;
mod notes_panel;
mod notifications;
mod panel_bridge;
#[cfg(all(test, target_os = "macos"))]
mod panel_capture_tests;
#[cfg(all(test, target_os = "macos"))]
mod project_capture_tests;
mod project_extensions;
mod panel_library;
mod panel_library_preview;
mod ghost;
mod panels;
#[cfg(test)]
mod parity_tests;
mod perf_gate;
mod perf_panel;
mod document_paths;
mod popover_drag;
mod play_range;
mod playback;
mod playhead;
#[cfg(test)]
mod pro_edit_tests;
mod pro_media;
mod project_library;
mod provider_keys;
mod providers;
mod publish;
mod quit_limit;
mod raster_overrides;
mod render_frames;
mod recent_work;
mod rows;
mod session;
mod speed_sheet;
mod region_attach;
mod settings_window;
mod shader_panel;
mod panel_titles;
mod shape_tool;
mod sheets;
mod shuttle;
mod skimming;
mod smoke;
mod storage;
mod pages;
mod store_motion;
mod store_window;
#[cfg(test)]
mod store_window_tests;
mod surface_routes;
mod surfaces;
#[cfg(test)]
mod takes_notes_tests;
mod takes_panel;
mod tasks_window;
mod telemetry;
mod text_host;
mod ticket;
mod timeline_surface;
#[cfg(test)]
mod timeline_tests;
mod transcription;
mod updates;
mod whats_new_sheet;
mod v4_native;
mod v4_quote;
mod v4_view;
#[cfg(test)]
mod v4_view_tests;
#[cfg(test)]
mod ui_latency_bench;
mod gesture_publish;
mod studio_panes;
mod studio_estimate_probe;
mod viewer2;
mod vector_panels;
mod viewer_overlays;
mod waveforms;
mod workspaces;

mod agent_glow;
mod faces;
mod overlays;
mod preview;
