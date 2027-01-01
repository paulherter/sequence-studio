// SPDX-License-Identifier: GPL-3.0-or-later
//! Checks of the stabilizer's analysis cache and frame maps through the crate's public API.

use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_gyroflow::{GyroAnalyses, GyroBackend, GyroEngine, GyroError, GyroState};
use sq_render::program::{GyroMaps, GyroReadiness};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Counts analyses and how many of them read the file (no donor); each takes `hold`.
struct Fake {
    runs: AtomicUsize,
    opened: AtomicUsize,
    hold: Duration,
}

struct Backend(Arc<Fake>);

impl GyroBackend for Backend {
    type Handle = String;
    fn analyze(
        &self,
        path: &Path,
        o: &GyroflowOptions,
        donor: Option<&String>,
        _: &dyn Fn(f64),
    ) -> Result<String, GyroError> {
        self.0.runs.fetch_add(1, Ordering::SeqCst);
        if donor.is_none() {
            self.0.opened.fetch_add(1, Ordering::SeqCst);
        }
        std::thread::sleep(self.0.hold);
        Ok(format!("{}@{}", path.display(), o.smoothness))
    }
}

fn fake(hold_ms: u64) -> Arc<Fake> {
    Arc::new(Fake { runs: AtomicUsize::new(0), opened: AtomicUsize::new(0), hold: Duration::from_millis(hold_ms) })
}

fn opts(smoothness: f64) -> GyroflowOptions {
    GyroflowOptions { smoothness, ..GyroflowOptions::default() }
}

fn wait<B: GyroBackend>(a: &GyroAnalyses<B>, path: &str, o: &GyroflowOptions) -> GyroState {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let s = a.state(path, o);
        if !matches!(s, GyroState::Analysing(_)) || Instant::now() > end {
            return s;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Q10a-4. Four stabilized clips, all analysed (the engine is told to keep four). One Smoothness value changes on clip
/// A; the next timeline hand-over prepares every clip again, as the playback engine does. The other clips keep their
/// analysis and no file is read again.
#[test]
fn a_new_option_value_of_one_clip_keeps_the_analyses_of_the_other_clips() {
    let f = fake(0);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    let clips = ["/a.mp4", "/b.mp4", "/c.mp4", "/d.mp4"];
    a.expect_keys(clips.len());
    for c in clips {
        a.prepare(c, &opts(50.0));
        assert_eq!(wait(&a, c, &opts(50.0)), GyroState::Ready);
    }
    a.prepare("/a.mp4", &opts(80.0)); // the slider moved on clip A
    let others: Vec<GyroState> = clips[1..].iter().map(|c| a.state(c, &opts(50.0))).collect();
    for c in &clips[1..] {
        a.prepare(c, &opts(50.0));
    }
    for c in &clips[1..] {
        assert_eq!(wait(&a, c, &opts(50.0)), GyroState::Ready);
    }
    assert_eq!(wait(&a, "/a.mp4", &opts(80.0)), GyroState::Ready);
    assert_eq!(others, vec![GyroState::Ready; 3], "another clip lost its only analysis");
    assert_eq!(f.opened.load(Ordering::SeqCst), clips.len(), "a clip's file was read and analysed again");
}

// check-change Q10a-4: the ignore attribute removed from both Q10a-4 tests (e0bec5437), the fix landed; the checks run now.
/// Q10a-4. A slider drag hands over ten values of one clip; only the values still needed are analysed.
#[test]
fn a_drag_over_ten_values_does_not_run_ten_analyses() {
    let f = fake(40);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    for s in 0..10 {
        a.prepare("/a.mp4", &opts(50.0 + f64::from(s)));
    }
    assert_eq!(wait(&a, "/a.mp4", &opts(59.0)), GyroState::Ready);
    std::thread::sleep(Duration::from_millis(500));
    let runs = f.runs.load(Ordering::SeqCst);
    assert!(runs <= 3, "ran {runs} analyses for one drag");
}

// check-change Q10a-3: no ignore attribute of Q10a-3 was never set; e0bec5437 only enabled Q10a-1/2/4 around it, no Q10a-3 assertion changed.
/// A 2 s synthetic clip with a `.gcsv` sidecar of a shaky camera (as the crate's own file test builds it).
fn shaky_clip() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let dir = std::env::temp_dir().join(format!("sq-gyro-q10a-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let clip = dir.join("shaky.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x180:r=30", "-c:v", "mpeg4"])
        .arg(&clip)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        return None; // guard-ok: not a skip, the only caller panics on None (a_frame_asked_for_during_a_reanalysis_...)
    }
    let mut csv = String::from(
        "GYROFLOW IMU LOG\nversion,1.1\nid,sqtest\ntscale,0.001\ngscale,0.001\nascale,0.001\nt,gx,gy,gz,ax,ay,az\n",
    );
    for t in 0..2000 {
        let gz = (500.0 * (f64::from(t) * 0.02).sin()).round();
        csv.push_str(&format!("{t},0,0,{gz},0,0,1000\n"));
    }
    std::fs::write(dir.join("shaky.gcsv"), csv).ok()?;
    Some((dir, clip))
}

// check-change gyro-3112: the engine no longer hands out the old smoothing under the new options at all (it counted as
// ready and jumped); the check is stricter: while the new one runs there is no map, and after it only the new map.
/// Q10a-3. Smoothness changes while the playhead rests on a frame: the monitor asks for that frame's map while the new
/// analysis runs. It never gets the old smoothing's map, and once the new smoothing is ready the same frame (playback and
/// export) gets the map of the new smoothing.
#[test]
fn a_frame_asked_for_during_a_reanalysis_gets_the_new_smoothing_once_it_is_ready() {
    let Some((dir, clip)) = shaky_clip() else { panic!("this test needs ffmpeg to build its clip") };
    let path = clip.to_str().expect("utf-8 temp path");
    let engine = GyroEngine::new();
    let ts = 500_000;
    let old_map = engine.map(path, &opts(5.0), ts, true).expect("the first analysis");
    let mut met_running = false;
    for s in (91..=100).rev() {
        let new = opts(f64::from(s));
        met_running |= engine.readiness(path, &new, Duration::ZERO) != GyroReadiness::Ready;
        let during = engine.map(path, &new, ts, false);
        assert!(during.is_none_or(|m| *m != *old_map), "the old smoothing stood in under the new options");
    }
    assert!(met_running, "no analysis was running: the test did not reach its case");
    let new = opts(90.0);
    let file = engine.analyses().wait_ready(path, &new).expect("the new analysis");
    let fresh = file.warp_map(ts).expect("a map of the new smoothing");
    assert!(fresh != *old_map, "the two smoothings give the same map: the clip does not test anything");
    // Playback: the first look asks the map thread, a later one finds the map.
    let end = Instant::now() + Duration::from_secs(10);
    let played = loop {
        if let Some(m) = engine.map(path, &new, ts, false) {
            break m;
        }
        assert!(Instant::now() < end, "the map thread gives no map");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(*played == fresh, "playback gets another map than the file computes");
    let after = engine.map(path, &new, ts, true).expect("the map after Ready");
    let _ = std::fs::remove_dir_all(dir);
    assert!(*after == fresh, "after Ready the frame is still warped with the map of the old smoothing");
}
