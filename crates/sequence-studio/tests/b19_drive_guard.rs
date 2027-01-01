//! B19: a driven run (`SQ_DRIVE`) never works on the user's real support folder. Measurement runs wrote recents,
//! autosaves and crash markers there. The app must end with an error before it touches anything when `SQ_DRIVE` is
//! set and `SQ_SUPPORT_DIR` is unset, is the real folder, or lies inside it.
//! Each case runs the real binary with its own home, so even a failing run cannot reach a real folder.

#![allow(clippy::expect_used, reason = "an integration test: a failed setup step must stop the test with its message")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn home(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sq-b19-guard-{}-{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp home");
    dir
}

/// The support folder the app takes for `home` when nothing overrides it.
fn real_support(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Sequence Studio")
    } else {
        home.join("data").join("Sequence Studio")
    }
}

/// Runs the app driven, with `support` as `SQ_SUPPORT_DIR`; returns (exit code, stderr). No display is passed on, so
/// a run that is not refused cannot open a window; it is ended after 30 s.
fn driven(home: &Path, support: Option<&Path>) -> (Option<i32>, String) {
    let script = home.join("drive.txt");
    std::fs::write(&script, "quit\n").expect("script");
    let err_path = home.join("stderr.txt");
    let err = std::fs::File::create(&err_path).expect("stderr file");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sequence-studio"));
    cmd.env_remove("SQ_SUPPORT_DIR")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("APPDATA", home.join("data"))
        .env("SQ_AUDIO_NULL", "1")
        .env("SQ_DRIVE", &script)
        .stdout(Stdio::null())
        .stderr(err);
    if let Some(dir) = support {
        cmd.env("SQ_SUPPORT_DIR", dir);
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
    (code, std::fs::read_to_string(&err_path).unwrap_or_default())
}

fn assert_refused(case: &str, home: &Path, support: Option<&Path>) {
    let real = real_support(home);
    let before = real.exists().then(|| std::fs::read_dir(&real).expect("list").count());
    let (code, err) = driven(home, support);
    let after = real.exists().then(|| std::fs::read_dir(&real).expect("list").count());
    let _ = std::fs::remove_dir_all(home);
    assert!(
        err.contains("SQ_DRIVE") && err.contains("SQ_SUPPORT_DIR"),
        "{case}: the driven run was not refused (exit {code:?}): {err}"
    );
    assert!(matches!(code, Some(c) if c != 0), "{case}: a refused run ends with an error, got {code:?}");
    assert_eq!(before, after, "{case}: the refused run wrote into the real support folder");
}

#[test]
fn a_driven_run_without_its_own_support_folder_is_refused() {
    let h = home("unset");
    assert_refused("unset", &h, None);
}

#[test]
fn a_driven_run_on_the_real_support_folder_is_refused() {
    let h = home("real");
    let real = real_support(&h);
    std::fs::create_dir_all(&real).expect("real folder");
    assert_refused("real", &h, Some(&real));
}

#[test]
fn a_driven_run_inside_the_real_support_folder_is_refused() {
    let h = home("inside");
    let inside = real_support(&h).join("bench");
    std::fs::create_dir_all(&inside).expect("folder");
    assert_refused("inside", &h, Some(&inside));
}

#[cfg(unix)]
#[test]
fn a_link_to_the_real_support_folder_is_refused() {
    let h = home("link");
    let real = real_support(&h);
    std::fs::create_dir_all(&real).expect("real folder");
    let link = h.join("looks-fresh");
    std::os::unix::fs::symlink(&real, &link).expect("link");
    assert_refused("link", &h, Some(&link));
}
