// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers behind the engine's limits, on synthetic 4K clips. Not checks: `cargo test --test measure -- --ignored --nocapture`.

use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_gyroflow::GyroFile;
use std::path::{Path, PathBuf};

/// A 26 s 4K 30 fps clip with a gyro log at `hz` samples a second (the owner's Dreh project: 24 files, 621 s).
fn clip(dir: &Path, name: &str, hz: u32) -> PathBuf {
    let clip = dir.join(format!("{name}.mp4"));
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=gray:d=26:s=3840x2160:r=30", "-c:v", "mpeg4"])
        .arg(&clip)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg builds the clip");
    let mut csv = format!(
        "GYROFLOW IMU LOG\nversion,1.1\nid,sqtest\ntscale,{}\ngscale,0.001\nascale,0.001\nt,gx,gy,gz,ax,ay,az\n",
        1.0 / f64::from(hz)
    );
    for t in 0..26 * hz {
        let s = f64::from(t) / f64::from(hz);
        let (gx, gz) = ((300.0 * (s * 9.0).sin()).round(), (500.0 * (s * 20.0).sin()).round());
        csv.push_str(&format!("{t},{gx},0,{gz},0,0,1000\n"));
    }
    assert!(std::fs::write(dir.join(format!("{name}.gcsv")), csv).is_ok(), "the sidecar");
    clip
}

fn resident_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|l| l.trim().split(' ').next()?.parse().ok());
    kb.unwrap_or(0.0) / 1024.0
}

#[test]
#[ignore = "a measurement, not a check"]
fn memory_of_one_analysis() {
    let dir = std::env::temp_dir().join(format!("sq-gyro-ram-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp folder");
    for hz in [200, 1000] {
        let mut held = Vec::new();
        for n in 0..5 {
            let path = clip(&dir, &format!("c{hz}-{n}"), hz);
            let before = resident_mb();
            let t = std::time::Instant::now();
            let f = GyroFile::open(&path).expect("open");
            let opened = (resident_mb(), t.elapsed());
            f.set_options(GyroflowOptions::default());
            f.recompute().expect("smooth");
            let smoothed = (resident_mb(), t.elapsed());
            let map = f.warp_map(1_000_000).is_some();
            println!(
                "{hz} Hz clip {n}: open +{:.1} MB {:.0?}, smooth +{:.1} MB {:.0?}, first map {map} +{:.1} MB {:.0?}",
                opened.0 - before,
                opened.1,
                smoothed.0 - opened.0,
                smoothed.1,
                resident_mb() - smoothed.0,
                t.elapsed()
            );
            held.push(f);
        }
        let f = held.last().expect("a clip");
        let t = std::time::Instant::now();
        for n in 0..60 {
            assert!(f.warp_map(2_000_000 + n * 33_333).is_some());
        }
        println!("{hz} Hz: one map {:.1} ms", t.elapsed().as_secs_f64() * 1e3 / 60.0);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "a measurement, not a check"]
fn size_and_time_of_a_stored_analysis() {
    let dir = std::env::temp_dir().join(format!("sq-gyro-disk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp folder");
    let path = clip(&dir, "c", 1000);
    let path = path.to_str().expect("utf-8");
    let o = GyroflowOptions::default();
    for start in 0..2 {
        let folder = dir.join("store");
        let e = sq_gyroflow::GyroEngine::with_folder(move || Some(folder.clone()));
        let t = std::time::Instant::now();
        let ok = e.analyses().wait_ready(path, &o).is_some();
        println!("start {start}: ready {ok} after {:.0?}, files read {}", t.elapsed(), e.files_read());
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
    for f in std::fs::read_dir(dir.join("store")).expect("store").flatten() {
        println!("{:?}: {:.2} MB", f.file_name(), f.metadata().map_or(0, |m| m.len()) as f64 / 1e6);
    }
    let _ = std::fs::remove_dir_all(dir);
}
