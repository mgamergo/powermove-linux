# Linux input and layout test matrix

## Shared controller

Run the Linux app tests in [the build guide](linux.md#headless-checks).
The following targeted tests passed with the shared controller. The GPUI
tests send events to test windows and use a test viewer. They do not verify
native input methods, graphical output or media playback on hardware.

| Area | Test coverage |
| --- | --- |
| Setup | `welcome_only_on_normal_launch_before_completion` checks launch filtering. `first_run_presents_the_shared_welcome_and_completes_non_account_steps` checks keyboard navigation, saving and dismissal. |
| Project window | `parity_open_new_project`, `parity_open_file_project`, `parity_open_from_library`, `parity_second_instance_handoff` `save_as_switches_the_active_file_and_preserves_the_original` and `parity_close_save_dont_save_and_cancel` |
| Media | `import_on_home_makes_a_project_for_the_media`, `parity_import_media_image_and_video`, `import_folder_and_sequence_commands_open_their_own_pickers` and `media_refresh_notices_a_modified_source_file` |
| Source preview | `project_panel_source_preview_seeks_and_cancels_on_close` checks panel requests. `source_picture_seeks_sequence_frames_and_honours_cancellation` checks decoded frame colours and cancellation. |
| Timeline | `parity_layer_edit_add_move_delete_and_undo_redo` and `parity_timeline_trim_split_and_move` |
| Export | `parity_export_immediate` and `parity_export_queued` exercise the coordinator with a test engine. `portable_video_round_trips_picture_and_sound` embeds video, deletes its source, reopens the project through the CLI and checks the exported frames and audio. |

## Earlier desktop checks

These results predate the shared controller becoming the Linux entry point.
Recheck them with a fresh profile. The original checks used
a Wayland session with Xwayland available, a debug build and throwaway profiles.
"Implemented" rows have code-level or targeted test coverage but still need a
repeat manual pass with a pointer automation driver.

| Area | Check | Result | Notes |
| --- | --- | --- | --- |
| Launch | Wayland workspace opens a project | Pass | The dock, viewer, timeline and panels render. |
| Launch | X11/Xwayland workspace opens a project | Pass | `env -u WAYLAND_DISPLAY DISPLAY=:0`; the X11 window is created and mapped. |
| Import | File picker import of an MP4 | Pass | The asset imports, places at the playhead, renders in the viewer and appears in the timeline. |
| Thumbnails | Project grid thumbnail for imported video | Pass after fix | A 320×180 cache PNG is written under `<profile>/media-cache/media-thumbnails/` and drawn on the card. |
| Thumbnails | Embedded media in `portable-media.pmv` | Existing failure | The fixture's embedded `Synthetic.png` still reports **Media unavailable**; this is a media-resolution issue separate from poster generation. |
| File drops | Project panel receives file paths in its documented `public.file-url` shape | Pass (unit) | `v4_view::tests::a_file_drop_carries_paths_under_the_key_the_project_panel_reads`. |
| File drops | Multi-file, folder, sequence and SVG admission | Implemented; manual pass pending | Linux now routes batches to the shared `Builtins::import_media` importer rather than taking only the first path. Pointer-driven file-manager DnD still needs verification. |
| File drops | Project item dragged inside Project or to timeline | Implemented; manual pass pending | Same-panel item drops now reach the panel's `drop` activation; timeline item placement was already wired. |
| Clipboard | Copy/paste a selected video layer with Ctrl+C/Ctrl+V | Pass | Paste creates `clip.mp4 2` on the timeline; the system clipboard carries plain-text layer names with typed internal metadata. |
| Clipboard | Copy/paste selected keyframes | Implemented; manual pass pending | Timeline `CopyKeys` now feeds the Linux application clipboard and paste uses the timeline's own paste plan. |
| Clipboard | Text copy/paste in panel fields and to/from other apps | Existing implementation; smoke pending | [The shell text input](../../apps/native/crates/shell/src/text_input.rs) handles Ctrl+C/X/V and selection editing. Secure fields allow paste and refuse copy and cut. |
| IME | Real ibus/fcitx5 composition | Not run | `ibus-daemon` is installed but was not running in the test session. The existing Wayland input-method protocol implementation remains the covered path. |
| Small layout | 1024×640 | Pass with notes | Project, viewer, timeline, Properties and Effects remain docked and scrollable; viewer transport controls are crowded. |
| Small layout | 800×600 | Failure | The shell keeps panels docked, but the Viewer panel's transport/time controls overlap or clip. |
| Workspace layout | Store reads/writes | Implemented; manual restart pass pending | Linux now exposes the kernel workspace store to the shell and sends shell workspace writes back to the kernel, matching macOS. |
