use pm_acceptance::headless;
macro_rules! tools {
    ($($name:ident),* $(,)?) => {$ (
        #[test] fn $name() { headless::check(stringify!($name)).unwrap(); }
    )*};
}
tools! { list_projects, create_project, open_project, manage_project, start_session,
finish_session, rollback_changes, get_timeline, select_layers, apply_commands,
edit_layer_strips, edit_video, export_captions, manage_media,
get_panel_layout, get_3d_scene }

/// `validate_effect` compiles a real shader through `pm-glsl-compiler`, which
/// `cargo test` does not build (the workflow builds it as its own step). The
/// scenario reports the missing prerequisite as a failure, so an inventory run
/// never counts it as a pass; this wrapper is the one place the gap may skip,
/// and it names the variable because libtest captures `eprintln!` on a
/// passing test.
#[test]
fn validate_effect() {
    // Only scenario A532 needs the helper; the catalog spec and the session
    // lifecycle are checked on every machine.
    headless::contract("validate_effect").unwrap();
    if !pm_acceptance::mcp_cases::glsl_compiler_ready() {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "skipped validate_effect: pm-glsl-compiler is not built; build it with \
                 `cargo build -p pm-glsl --bin pm-glsl-compiler` or set POWERMOVE_GLSL_COMPILER\n"
            ),
        );
        return;
    }
    headless::scenarios("validate_effect").unwrap();
}

#[test]
fn packed_save_preserves_named_files_and_independent_library_exports() {
    headless::packed_save().unwrap();
}

#[test]
fn utf16_ingress_preserves_authored_code_units_and_source_bytes() {
    headless::utf16_ingress().unwrap();
}

#[test]
fn registry_doubles_cannot_promote_full_media_bodies() {
    for tool in [
        "list_media",
        "check_project",
        "get_project_state",
        "project_memory",
    ] {
        assert!(headless::check(tool).is_err());
        let report = pm_acceptance::main_reference::run(
            &pm_acceptance::catalog::Catalog::embedded().unwrap(),
            &pm_acceptance::runner::Filter {
                workflow: None,
                case: Some(format!("MAIN.MCP.{tool}.behavior")),
            },
            &[],
            None,
        )
        .unwrap();
        assert_eq!(report.counts(), (0, 0, 1));
        assert_eq!(report.exit_code(true), 2);
    }
}
