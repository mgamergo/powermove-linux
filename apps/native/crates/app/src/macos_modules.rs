mod agent_clients;
mod agent_glow;
#[cfg(test)]
mod builtins_tests;
#[cfg(test)]
mod cloud_tests;
mod colour_panel;
mod expression_sheet;
mod ext_capabilities;
mod extension_authoring;
mod extension_history;
mod extension_template;
mod extension_transfer;
mod extension_vars;
mod faces;
mod file_coordination;
mod first_run_stage;
mod fork_auto_rebase;
mod gesture_publish;
mod info_button;
#[cfg(test)]
mod gizmo_tests;
#[cfg(test)]
mod gpui_memory_tests;
mod keyframe_sheets;
#[path = "surfaces/library.rs"]
mod library_surface;
mod mcp_extensions;
mod mcp_services;
#[cfg(debug_assertions)]
mod memory_review;
mod migration_report;
#[cfg(test)]
#[path = "../../../vendor/gpui-ce/crates/gpui_macos/src/native_text_selection.rs"]
mod native_text_selection;
mod overlays;
#[cfg(test)]
mod panel_capture_tests;
#[cfg(test)]
mod panel_thumb_tests;
#[cfg(test)]
mod parity_tests;
mod perf_gate;
mod playback;
mod playhead;
mod popover_drag;
mod preview;
#[cfg(test)]
mod pro_edit_tests;
#[cfg(test)]
mod project_capture_tests;
mod provider_keys;
mod providers;
mod publish;
mod quick_look;
mod quit_limit;
mod settings_window;
mod sheets;
mod sign_in;
mod smoke;
mod speed_sheet;
// Development builds only (it draws with `pm_shell::capture_app`); the
// stage tests run in them.
#[cfg(debug_assertions)]
mod stage_capture;
mod star_nudge;
mod store_motion;
#[cfg(test)]
mod store_window_tests;
mod tabs;
mod ticket;
#[cfg(test)]
mod timeline_tests;
#[cfg(test)]
mod ui_latency_bench;
mod updates;
mod viewer_overlays;
mod whats_new_sheet;
