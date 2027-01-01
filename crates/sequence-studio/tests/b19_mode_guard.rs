//! B19-2: every automated run of the app (a bench, shot, soak or export mode on the command line, or a run switch in
//! the environment) works on its own support folder. Without `SQ_SUPPORT_DIR`, or with the real folder, the app ends
//! with an error before it reads or writes anything. One test per mode and per switch; each runs the real binary with
//! its own home, so a failing run cannot reach a real folder.

#![allow(clippy::expect_used, reason = "an integration test: a failed setup step must stop the test with its message")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn real_support(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Sequence Studio")
    } else {
        home.join("data").join("Sequence Studio")
    }
}

/// Runs the app with `args` and `envs` in a home of its own; `support` is `SQ_SUPPORT_DIR` relative to that home
/// (`"REAL"` = the real folder of that home). Returns (exit code, stderr, whether the real folder exists afterwards).
fn run(case: &str, args: &[&str], envs: &[(&str, &str)], support: Option<&str>) -> (Option<i32>, String, bool) {
    let home = std::env::temp_dir().join(format!("sq-b19-mode-{}-{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("temp home");
    let real = real_support(&home);
    let err_path = home.join("stderr.txt");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sequence-studio"));
    for name in ["SQ_SUPPORT_DIR", "WAYLAND_DISPLAY", "DISPLAY", "SQ_DRIVE"] {
        cmd.env_remove(name);
    }
    cmd.current_dir(&home)
        .args(args)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("APPDATA", home.join("data"))
        .env("SQ_AUDIO_NULL", "1")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&err_path).expect("stderr file"));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    match support {
        Some("REAL") => {
            std::fs::create_dir_all(&real).expect("real folder");
            cmd.env("SQ_SUPPORT_DIR", &real);
        }
        Some(dir) => {
            cmd.env("SQ_SUPPORT_DIR", home.join(dir));
        }
        None => {}
    }
    let mut child = cmd.spawn().expect("the app starts");
    let start = Instant::now();
    let code = loop {
        match child.try_wait().expect("wait") {
            Some(status) => break status.code(),
            None if start.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let err = std::fs::read_to_string(&err_path).unwrap_or_default();
    let touched = real.exists() && std::fs::read_dir(&real).is_ok_and(|d| d.count() > 0);
    let _ = std::fs::remove_dir_all(&home);
    (code, err, touched)
}

const REFUSAL: &str = "needs SQ_SUPPORT_DIR";

fn assert_refused(case: &str, args: &[&str], envs: &[(&str, &str)]) {
    for support in [None, Some("REAL")] {
        let (code, err, touched) = run(case, args, envs, support);
        let how = if support.is_some() { "on the real folder" } else { "without SQ_SUPPORT_DIR" };
        assert!(
            err.contains(REFUSAL) || err.contains("refuses SQ_SUPPORT_DIR"),
            "{case} {how}: the run was not refused (exit {code:?}): {err}"
        );
        assert!(matches!(code, Some(c) if c != 0), "{case} {how}: a refused run ends with an error, got {code:?}");
        assert!(!touched, "{case} {how}: the refused run wrote into the real support folder");
    }
}

macro_rules! refused_mode {
    ($($name:ident: $args:expr;)*) => { $(
        #[test]
        fn $name() {
            assert_refused(stringify!($name), &$args, &[]);
        }
    )* };
}

macro_rules! refused_switch {
    ($($name:ident: $var:expr;)*) => { $(
        #[test]
        fn $name() {
            assert_refused(stringify!($name), &[], &[($var, "out/x")]);
        }
    )* };
}

refused_mode! {
    ui_shot_mode: ["--ui-shot", "a.png"];
    a11y_dump_mode: ["--a11y-dump", "a.txt"];
    use_pass_mode: ["--use-pass", "sweep"];
    play_bench_mode: ["p.sqproj", "--play-bench", "o.txt"];
    edit_bench_mode: ["p.sqproj", "--edit-bench", "o.json"];
    workflow_bench_mode: ["p.sqproj", "--workflow-bench", "o.json", "--script", "drag"];
    play_start_mode: ["p.sqproj", "--play-start", "o.txt"];
    soak_mode: ["--soak", "o.txt"];
    engine_bench_mode: ["--engine-bench", "o.txt"];
    present_check_mode: ["--present-check", "o.txt"];
    start_error_shot_mode: ["--start-error-shot", "e.png"];
    perf_project_mode: ["--perf-project", "o.sqproj", "--media", "m"];
    bench_project_mode: ["--bench-project", "work", "--media", "m"];
    mask_eval_mode: ["--mask-eval", "o.txt"];
}

refused_switch! {
    drive_switch: "SQ_DRIVE";
    present_dump_switch: "SQ_PRESENT_DUMP";
    frame_csv_switch: "SQ_FRAME_CSV";
    rss_log_switch: "SQ_RSS_LOG";
    window_scrublog_switch: "SQ_WINDOW_SCRUBLOG";
    window_playlog_switch: "SQ_WINDOW_PLAYLOG";
    resize_log_switch: "SQ_RESIZE_LOG";
    play_probe_switch: "SQ_PLAY_PROBE";
    latency_log_switch: "SQ_LATENCY_LOG";
    fault_inject_switch: "SQ_FAULT_INJECT";
    shared_ui_shot_switch: "SQ_SHARED_UI_SHOT";
}

/// `--export` is the user's documented command-line export: on its own it is not an automated run. Together with a
/// harness switch the run is automated and needs its own folder like every other.
#[test]
fn an_export_with_a_harness_switch_is_refused() {
    assert_refused("export_drive", &["p.sqproj", "--export", "o.mp4"], &[("SQ_DRIVE", "out/x")]);
    assert_refused("export_frame_csv", &["p.sqproj", "--export", "o.mp4"], &[("SQ_FRAME_CSV", "out/x")]);
}

/// A plain `--export` (no harness switch, no `SQ_SUPPORT_DIR`) passes the guard and runs the export code on the real
/// folder of its home: here it ends with the export's own message for an unknown preset, not with the guard's.
#[test]
fn a_plain_export_is_the_users_tool_and_is_not_refused() {
    let (code, err, touched) =
        run("export_plain", &["p.sqproj", "--export", "o.mp4", "--preset", "No such preset"], &[], None);
    assert!(!err.contains(REFUSAL), "a plain --export was refused (exit {code:?}): {err}");
    assert!(
        err.contains("Unknown preset") || err.contains("p.sqproj"),
        "the export code did not run (exit {code:?}): {err}"
    );
    assert!(touched, "a plain --export works on the real support folder of its home (log and crash folders)");
}

/// The whole user flow: a project is made (an automated step, on its own folder), then a plain `--export` with a temp
/// home and no `SQ_SUPPORT_DIR` writes the file with a built-in preset and exits 0. Needs FFmpeg, a graphics device and
/// the bench media (the folder `SQ_BENCH_MEDIA`); a missing input prints SKIPPED, and fails the test when `SQ_REQUIRE_MEDIA=1` is set.
#[test]
fn a_plain_export_writes_the_file_and_exits_0() {
    let media = std::env::var_os("SQ_BENCH_MEDIA").map(PathBuf::from);
    let Some(media) = media.filter(|m| m.is_dir()) else {
        sq_os::skip_test!("no bench media folder (set SQ_BENCH_MEDIA, make it with scripts/perf-media.sh)");
    };
    // The project needs these files; a folder without them used to end in "could not be made" and a green skip.
    for name in ["pl-4k-hevc.mp4", "pl-v2a.mp4", "pl-v2b.mp4", "pl-v3.mp4", "pl-v4.mp4", "pl-music.m4a", "pl-voice.m4a"]
    {
        sq_os::require_media!(media.join(name));
    }
    let work = std::env::temp_dir().join(format!("sq-b19-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let home = work.join("home");
    std::fs::create_dir_all(&home).expect("temp home");
    let app = |args: &[&str], own: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sequence-studio"));
        for name in ["SQ_SUPPORT_DIR", "WAYLAND_DISPLAY", "DISPLAY", "SQ_DRIVE"] {
            cmd.env_remove(name);
        }
        cmd.args(args)
            .current_dir(&work)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("APPDATA", home.join("data"))
            .env("SQ_AUDIO_NULL", "1")
            .env("SQ_NO_EXTERNAL_OPEN", "1");
        if own {
            cmd.env("SQ_SUPPORT_DIR", work.join("support-make"));
        }
        cmd.output().expect("the app runs")
    };
    let media_text = media.to_string_lossy().into_owned();
    let made = app(&["--perf-project", "p.sqproj", "--media", &media_text], true);
    if !made.status.success() {
        let _ = std::fs::remove_dir_all(&work);
        sq_os::skip_test!("skipped: the project could not be made: {}", String::from_utf8_lossy(&made.stderr));
    }
    let out = app(&["p.sqproj", "--export", "o.mp4", "--range", "0,1", "--overwrite"], false);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let (file, real) = (work.join("o.mp4"), real_support(&home));
    let (size, used_real) = (std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0), real.exists());
    let _ = std::fs::remove_dir_all(&work);
    assert!(!err.contains(REFUSAL), "a plain --export was refused: {err}");
    if err.contains("encoder") || err.contains("graphics") || err.contains("ffmpeg") || err.contains("FFmpeg") {
        sq_os::skip_test!("skipped: this machine cannot export: {err}");
    }
    assert!(out.status.success(), "a plain --export failed (exit {:?}): {err}", out.status.code());
    assert!(size > 500, "no export file was written: {err}");
    assert!(used_real, "a plain --export works on the real support folder of its home");
}

/// The user's own command-line tools keep working on the real folder.
#[test]
fn listing_presets_is_not_an_automated_run() {
    let (code, err, _) = run("list_presets", &["--list-presets"], &[], None);
    assert!(!err.contains(REFUSAL), "--list-presets was refused (exit {code:?}): {err}");
}

/// An automated run with a folder of its own passes the guard (what it does then is not this test's matter).
#[test]
fn an_automated_run_on_its_own_folder_passes_the_guard() {
    let (code, err, touched) = run("own", &["--soak", "o.txt"], &[("SQ_SOAK_SECS", "1")], Some("support-a1"));
    assert!(!err.contains(REFUSAL) && !err.contains("refuses SQ_SUPPORT_DIR"), "refused (exit {code:?}): {err}");
    assert!(!touched, "a run on its own folder wrote into the real one");
}
