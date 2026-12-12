use super::*;
use crate::surfaces::library_failure::Failure;
use pm_services::ServiceErrorCode;

fn format() -> Format {
    Format {
        width: 1920,
        height: 1080,
        fps: 30.0,
        duration: 10.0,
        background: "#09090A".into(),
    }
}

#[test]
fn new_project_defaults_current_format_and_uniqued_untitled_name() {
    let current = Format {
        width: 1080,
        height: 1920,
        fps: 30000.0 / 1001.0,
        duration: 12.5,
        background: "#12345678".into(),
    };
    let f = NewProjectForm::new(
        "owner".into(),
        Some(&current),
        &format(),
        &["Untitled".into(), "Untitled 2".into()],
    );
    assert_eq!(f.name, "Untitled 3");
    assert_eq!(f.values().unwrap().format, current);
    assert_eq!(f.linked, Some(true));
    let f = NewProjectForm::new("owner".into(), None, &format(), &[]);
    assert_eq!(f.name, "Untitled");
    assert_eq!(f.values().unwrap().format, format());
}

#[test]
fn preset_copy_dimensions_and_manual_edits_switch_to_custom() {
    assert_eq!(
        pm_builtins::RESOLUTIONS.map(|p| p.0),
        [
            "4K UHD · 3840×2160",
            "HD 1080p · 1920×1080",
            "HD 720p · 1280×720",
            "Vertical HD · 1080×1920",
            "Portrait 4:5 · 1080×1350",
            "Square · 1080×1080"
        ]
    );
    let mut f = NewProjectForm::new("owner".into(), None, &format(), &[]);
    for (index, (_, w, h)) in pm_builtins::RESOLUTIONS.iter().enumerate() {
        f.choose_preset(Some(index)).unwrap();
        assert_eq!(f.width, w.to_string());
        assert_eq!(f.height, h.to_string());
    }
    f.edit_size("1920".into(), "1080".into()).unwrap();
    assert_eq!(f.preset, None);
}

#[test]
fn live_validation_preserves_drafts_and_exact_error_strings() {
    let mut f = NewProjectForm::new("owner".into(), None, &format(), &[]);
    f.name = "  ".into();
    f.width = "15".into();
    f.height = "8193".into();
    f.fps = "NaN".into();
    let v = f.validation();
    assert_eq!(v.name, Some("Enter a name."));
    assert_eq!(v.size, Some("Enter a size from 16 to 8192 pixels."));
    assert_eq!(v.fps, Some("Enter a frame rate from 1 to 240 fps."));
    assert!(!f.can_create());
    f.name = "Film".into();
    f.width = "16".into();
    f.height = "8192".into();
    f.fps = "240".into();
    f.duration = "3600.1".into();
    assert_eq!(
        f.validation().duration,
        Some("Enter a duration up to 1 hour.")
    );
    f.duration = "0.1".into();
    assert!(f.can_create());
    assert_eq!(f.values().unwrap().format.width, 16);
    assert_eq!(f.height, "8192");
}

#[test]
fn timecode_preserves_exact_rate_and_rejects_drop_frame_and_bad_fields() {
    assert_eq!(parse_duration("00:01:02:15", 30.0), Some(62.5));
    assert!((parse_duration("00:01:00:00", 30000.0 / 1001.0).unwrap() - 60.06).abs() < 1e-10);
    for value in [
        "00:00:00:30",
        "00:60:00:00",
        "00:00:60:00",
        "00:00:00;02",
        "1:2",
        "-1:00:00:00",
        "00::00:00",
    ] {
        assert_eq!(parse_duration(value, 30.0), None);
    }
}

#[test]
fn reviewed_timecode_rejects_skipped_labels_and_non_drop_rates() {
    for (fps, drop) in [
        (29.97, 2_u32),
        (59.94, 4),
        (30000. / 1001., 2),
        (60000. / 1001., 4),
    ] {
        assert_eq!(parse_duration("00:01:00;00", fps), None);
        assert_eq!(
            parse_duration(&format!("00:01:00;{drop:02}"), fps),
            Some(f64::from(fps.ceil() as u32 * 60) / fps)
        );
        assert_eq!(
            parse_duration("00:10:00;00", fps),
            Some((fps.ceil() * 600. - f64::from(drop) * 9.) / fps)
        );
    }
    let mut f = NewProjectForm::new("w".into(), None, &format(), &[]);
    f.fps = "24".into();
    f.duration = "00:01:00;00".into();
    assert_eq!(f.validation().duration, Some(DROP_FRAME_ERROR));
    assert!(!f.can_create());
    f.duration = "00:01:00:00".into();
    assert!(f.can_create());
}

#[test]
fn reviewed_link_and_admitted_creation_have_exact_controls() {
    let mut f = NewProjectForm::new("w".into(), None, &format(), &[]);
    assert_eq!(f.linked, Some(true));
    assert_eq!(
        f.link_presentation(),
        ("link", "Lock aspect ratio", "Unlock Aspect Ratio")
    );
    f.edit_dimension(true, "960".into()).unwrap();
    assert_eq!(f.height, "540");
    f.linked = Some(false);
    f.edit_dimension(true, "1920".into()).unwrap();
    assert_eq!(f.height, "540");
    f.submitting = true;
    assert_eq!(f.buttons(), ("Creating…", false, false));
    assert_eq!(f.edit_dimension(false, "1080".into()), Err(Failure::Busy));
    f.submitting = false;
    assert_eq!(f.buttons(), ("Create", true, true));
}

/// A duration seeded from a composition shows at most two decimals and
/// stays frame-exact while its text is left as shown; typed, it is what
/// was typed. The frame rate the same (29.97 for 30000/1001).
#[test]
fn a_seeded_duration_shows_two_decimals_and_stays_exact() {
    let seed = Format {
        fps: 30000. / 1001.,
        duration: 2206. / 30.,
        ..format()
    };
    let mut f = NewProjectForm::new("w".into(), Some(&seed), &format(), &[]);
    assert_eq!(f.duration, "73.53");
    assert_eq!(f.fps, "29.97");
    let made = f.values().unwrap().format;
    assert_eq!(made.duration, 2206. / 30.);
    assert_eq!(made.fps, 30000. / 1001.);
    f.duration = "12.5".into();
    assert_eq!(f.values().unwrap().format.duration, 12.5);
}

fn authored_project() -> NewProject {
    NewProject {
        name: "  Exact Film  ".into(),
        output: ProjectOutput::Sdr,
        mastering_peak: DEFAULT_MASTERING_PEAK,
        format: Format {
            width: 1280,
            height: 720,
            fps: 30000.0 / 1001.0,
            duration: 2206.0 / 30.0,
            background: "#AaBbCcDD".into(),
        },
    }
}

#[test]
fn project_value_authors_fields_and_a_shaped_composition_id() {
    let input = authored_project();
    let value = project_value("Pproject", &input).unwrap();
    assert_eq!(value.get("id").and_then(Value::as_str), Some("Pproject"));
    assert_eq!(
        value.get("name").and_then(Value::as_str),
        Some("Exact Film")
    );
    assert_eq!(value.get("w").and_then(Value::as_f64), Some(1280.0));
    assert_eq!(value.get("h").and_then(Value::as_f64), Some(720.0));
    assert_eq!(
        value.get("fps").and_then(Value::as_f64),
        Some(30000.0 / 1001.0)
    );
    assert_eq!(
        value.get("dur").and_then(Value::as_f64),
        Some(2206.0 / 30.0)
    );
    assert_eq!(value.get("bg").and_then(Value::as_str), Some("#AaBbCcDD"));
    assert_eq!(
        value
            .get("work")
            .and_then(Value::as_array)
            .map(|work| work.iter().filter_map(Value::as_f64).collect::<Vec<_>>()),
        Some(vec![0.0, 2206.0 / 30.0])
    );
    assert_eq!(value.get("compName").and_then(Value::as_str), Some("Main"));
    let comp_id = value.get("compId").and_then(Value::as_str).unwrap();
    assert_eq!(comp_id.len(), 8);
    assert!(comp_id.starts_with('C'));
    assert!(
        comp_id[1..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    );
}

#[test]
fn project_value_refuses_invalid_input_at_the_service_boundary() {
    let mut invalid = vec![authored_project()];
    invalid[0].name = "  ".into();
    for (width, height) in [(15, 720), (8193, 720), (1280, 15), (1280, 8193)] {
        let mut project = authored_project();
        project.format.width = width;
        project.format.height = height;
        invalid.push(project);
    }
    for fps in [f64::NAN, f64::INFINITY, 0.9, 240.1] {
        let mut project = authored_project();
        project.format.fps = fps;
        invalid.push(project);
    }
    for duration in [f64::NAN, f64::INFINITY, 0.09, 3600.1] {
        let mut project = authored_project();
        project.format.duration = duration;
        invalid.push(project);
    }
    for background in ["", "#123", "#1234567", "1234567", "#12345g"] {
        let mut project = authored_project();
        project.format.background = background.into();
        invalid.push(project);
    }
    for project in invalid {
        assert_eq!(
            project_value("Pproject", &project),
            Err(Failure::Service(ServiceErrorCode::InvalidInput))
        );
    }
}
