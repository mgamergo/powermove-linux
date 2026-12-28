#[path = "linux_compile/application_panels.rs"]
mod application_panels;
#[path = "linux_compile/agent_clients.rs"]
mod compile_agent_clients;
#[path = "linux_compile/agent_ops.rs"]
mod compile_agent_ops;
#[path = "linux_compile/agent_view.rs"]
mod compile_agent_view;
#[path = "linux_compile/agents.rs"]
mod compile_agents;
#[path = "linux_compile/canvas_text.rs"]
mod compile_canvas_text;
#[path = "linux_compile/clipboard.rs"]
mod compile_clipboard;
#[path = "linux/key_prompt.rs"]
mod compile_key_prompt;
#[path = "linux_compile/settings.rs"]
mod compile_settings;
#[path = "linux_compile/settings_form.rs"]
mod settings_form;
#[cfg(test)]
mod compile_shell;
#[path = "linux_compile/composition_sheet.rs"]
mod composition_sheet;
#[path = "linux_compile/editing_sheets.rs"]
mod editing_sheets;
mod linux;
mod linux_output;
#[path = "linux_compile/region_attach.rs"]
mod region_attach;
mod scopes_panel;

use surfaces::library as library_surface;
