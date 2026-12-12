#![cfg(target_os = "linux")]

use std::process::Command;

#[test]
fn export_runs_without_a_display_or_an_editor_profile() {
    let root = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_powermove-native");
    let run = |args: &[&str]| {
        Command::new(bin)
            .current_dir(root.path())
            .env("HOME", root.path())
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .args(args)
            .output()
            .unwrap()
    };
    let usage = run(&["--export"]);
    assert!(!usage.status.success());
    assert!(String::from_utf8_lossy(&usage.stderr).contains("--export PROJECT.pmv"));
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../acceptance/data/fixtures/portable-media.pmv"
        ),
        root.path().join("source.pmv"),
    )
    .unwrap();
    let invalid = run(&["--export", "source.pmv", "movie.bad"]);
    assert!(!invalid.status.success());
    let error = String::from_utf8_lossy(&invalid.stderr);
    assert!(error.contains(".mp4 video or .png still"), "{error}");
    assert!(!root.path().join("movie.bad").exists());
}

/// Exercise real media extraction, decode, timeline evaluation and encoding
/// without a window. Run explicitly on a machine with Vulkan and FFmpeg.
#[test]
#[ignore = "requires Vulkan and FFmpeg"]
fn portable_video_round_trips_picture_and_sound() {
    use pm_kernel::project_io::{MediaEntry, MediaSource, SaveOptions, SaveTarget};
    use std::sync::Arc;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let ffmpeg = |args: &[&str]| {
        let result = Command::new("ffmpeg")
            .current_dir(dir)
            .args(["-nostdin", "-loglevel", "error"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    };
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=red:s=128x72:r=24:d=0.5",
        "-f",
        "lavfi",
        "-i",
        "color=blue:s=128x72:r=24:d=0.5",
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:r=48000:d=1",
        "-filter_complex",
        "[0:v][1:v]concat=n=2:v=1:a=0[v]",
        "-map",
        "[v]",
        "-map",
        "2:a",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        "source.mp4",
    ]);
    let source = dir.join("source.mp4");
    let bytes = std::fs::read(&source).unwrap();
    let project = pm_model::json::parse(r##"{
        "id":"roundtrip","name":"Round trip","compId":"main","w":128,"h":72,
        "fps":24,"dur":1,"work":[0,1],"bg":"#000000","comps":{},
        "assets":{"clip":{"id":"clip","type":"video","kind":"video","name":"clip","w":128,"h":72,"dur":1,"hasAudio":true}},
        "layers":[{"id":"v","type":"video","name":"Clip","from":0,"dur":1,"on":true,
        "p":{"position.x":{"v":64,"kf":[]},"position.y":{"v":36,"kf":[]},
        "scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"opacity":{"v":100,"kf":[]}},
        "fx":[],"masks":[],"d":{"asset":"clip","w":128,"h":72,"speed":1,"trim":0,"embeddedAudio":true,"audioGain":1}}]
    }"##).unwrap();
    let mut store = pm_kernel::DocumentStore::new_untitled(project);
    store.media_mut().insert(MediaEntry {
        id: "clip".into(),
        media_type: "video/mp4".into(),
        revision: "r1".into(),
        source: MediaSource::Memory(Arc::from(bytes)),
    });
    let plan = store
        .prepare_save(
            SaveTarget::SaveAs {
                path: dir.join("film.pmv"),
                replace: false,
            },
            SaveOptions::default(),
        )
        .unwrap();
    store.finish_save(plan.run().unwrap()).unwrap();
    std::fs::remove_file(source).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_powermove-native"))
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .args(["--export", "film.pmv", "output.mp4"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let rgb = ffmpeg(&[
        "-i",
        "output.mp4",
        "-vf",
        "scale=1:1",
        "-pix_fmt",
        "rgb24",
        "-f",
        "rawvideo",
        "-",
    ]);
    assert_eq!(rgb.len(), 24 * 3);
    assert!(rgb[0] > 150 && rgb[2] < 60, "first pixel {:?}", &rgb[..3]);
    assert!(rgb[69] < 60 && rgb[71] > 150, "last pixel {:?}", &rgb[69..]);
    let audio = ffmpeg(&[
        "-i",
        "output.mp4",
        "-map",
        "0:a:0",
        "-ac",
        "1",
        "-ar",
        "48000",
        "-f",
        "s16le",
        "-",
    ]);
    assert!(audio.len() >= 47000 * 2);
    assert!(
        audio
            .chunks_exact(2)
            .any(|v| i16::from_le_bytes([v[0], v[1]]).unsigned_abs() > 500)
    );
}
