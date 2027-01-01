// SPDX-License-Identifier: GPL-3.0-or-later
//! The app ends right after the last analysis: every finished one is on disk, nothing half written stays.

use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_gyroflow::{GyroEngine, GyroState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CLIPS: usize = 24;

/// `CLIPS` small clips with a log each.
fn clips(dir: &Path) -> Vec<String> {
    let first = dir.join("c0.mp4");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x180:r=30", "-c:v", "mpeg4"])
        .arg(&first)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "this test needs ffmpeg to build its clips");
    let mut csv = String::from(
        "GYROFLOW IMU LOG\nversion,1.1\nid,sqtest\ntscale,0.001\ngscale,0.001\nascale,0.001\nt,gx,gy,gz,ax,ay,az\n",
    );
    for t in 0..2000 {
        csv.push_str(&format!("{t},0,0,{},0,0,1000\n", (500.0 * (f64::from(t) * 0.02).sin()).round()));
    }
    (0..CLIPS)
        .map(|n| {
            let p = dir.join(format!("c{n}.mp4"));
            assert!(n == 0 || std::fs::copy(&first, &p).is_ok());
            assert!(std::fs::write(p.with_extension("gcsv"), &csv).is_ok());
            p.to_string_lossy().into_owned()
        })
        .collect()
}

fn started(folder: &Path) -> GyroEngine {
    let f = folder.to_path_buf();
    GyroEngine::with_folder(move || Some(f.clone()))
}

fn analyse_all(e: &GyroEngine, project: &[(String, GyroflowOptions)]) {
    e.analyses().keep_project(project);
    let end = Instant::now() + Duration::from_secs(60);
    while !project.iter().all(|(p, o)| e.analyses().state(p, o) == GyroState::Ready) {
        assert!(Instant::now() < end, "the analyses do not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn names(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

#[test]
fn ending_right_after_the_last_analysis_loses_none_and_the_next_start_reads_no_clip() {
    let dir = std::env::temp_dir().join(format!("sq-gyro-end-{}", std::process::id()));
    let folder = dir.join("store");
    assert!(std::fs::create_dir_all(&folder).is_ok());
    let project: Vec<_> = clips(&dir).into_iter().map(|p| (p, GyroflowOptions::default())).collect();
    // Half written by a start that crashed; and a file that is not ours.
    let left = folder.join("0123456789abcdef-0123456789abcdef.77.tmp");
    let foreign = folder.join("notes.tmp");
    assert!(std::fs::write(&left, "x").is_ok() && std::fs::write(&foreign, "x").is_ok());
    let first = started(&folder);
    analyse_all(&first, &project);
    let t = Instant::now();
    first.finish_storing(Duration::from_secs(2)); // END
    let took = t.elapsed();
    let after = names(&folder);
    let stored = after.iter().filter(|p| p.extension().is_some_and(|x| x == "sqgyro")).count();
    println!("stored {stored} of {CLIPS}, the end took {took:.0?}");
    assert_eq!(stored, CLIPS, "analyses are missing on disk");
    assert!(took < Duration::from_millis(2500), "the end hangs: {took:?}");
    assert!(!left.exists() && foreign.exists(), "{after:?}");
    assert_eq!(after.len(), CLIPS + 1, "half written entries stay: {after:?}");
    let second = started(&folder);
    analyse_all(&second, &project);
    assert_eq!(second.files_read(), 0, "clips were read again");
    let _ = std::fs::remove_dir_all(dir);
}
