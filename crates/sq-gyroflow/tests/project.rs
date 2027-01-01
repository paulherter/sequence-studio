// SPDX-License-Identifier: GPL-3.0-or-later
//! What the monitor may rely on: a project's analyses stay for as long as the project uses them, and "ready" always means
//! the clip's own smoothing.

use parking_lot::Mutex;
use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_gyroflow::{GyroAnalyses, GyroBackend, GyroError, GyroState};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Records which files were read (analysed without a donor); each analysis takes `hold`.
struct Fake {
    read: Mutex<Vec<String>>,
    runs: std::sync::atomic::AtomicUsize,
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
        self.0.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if donor.is_none() {
            self.0.read.lock().push(path.display().to_string());
        }
        std::thread::sleep(self.0.hold);
        Ok(format!("{}@{}", path.display(), o.smoothness))
    }
}

fn fake(hold_ms: u64) -> Arc<Fake> {
    Arc::new(Fake { read: Mutex::new(Vec::new()), runs: Default::default(), hold: Duration::from_millis(hold_ms) })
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

/// The files and stabilized clip counts of the owner's three sequences (BELEGE I-ursachen-3112, A).
fn sequences() -> Vec<(Vec<String>, usize)> {
    [("reno", 8, 16), ("buds", 6, 11), ("tcl", 11, 17)]
        .into_iter()
        .map(|(n, files, clips)| ((0..files).map(|i| format!("/{n}{i}.mp4")).collect(), clips))
        .collect()
}

/// What playback does when a sequence is shown: say how many clips it has, ask for each file.
fn show(a: &GyroAnalyses<Backend>, files: &[String], clips: usize) {
    a.expect_keys(clips);
    for f in files {
        let _ = a.get(f, &opts(50.0));
    }
    for f in files {
        assert_eq!(wait(a, f, &opts(50.0)), GyroState::Ready);
    }
}

#[test]
fn coming_back_to_a_sequence_reads_no_file_again() {
    let f = fake(0);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    let all = sequences();
    let project: Vec<(String, GyroflowOptions)> =
        all.iter().flat_map(|(files, _)| files.iter().map(|f| (f.clone(), opts(50.0)))).collect();
    a.keep_project(&project);
    for (files, clips) in &all {
        show(&a, files, *clips);
    }
    let before = f.read.lock().len();
    assert_eq!(before, 25, "every file is read once");
    for (files, clips) in &all {
        show(&a, files, *clips);
    }
    let again = f.read.lock().len() - before;
    assert_eq!(again, 0, "files read again on the way back");
}

#[test]
fn three_settings_of_one_file_all_stay() {
    let f = fake(0);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    let keys: Vec<(String, GyroflowOptions)> =
        [20.0, 50.0, 80.0].into_iter().map(|s| ("/a.mp4".to_string(), opts(s))).collect();
    a.keep_project(&keys);
    for (p, o) in &keys {
        let _ = a.get(p, o);
        assert_eq!(wait(&a, p, o), GyroState::Ready);
    }
    for (p, o) in &keys {
        assert_eq!(a.state(p, o), GyroState::Ready, "smoothness {}", o.smoothness);
    }
}

#[test]
fn the_shown_sequence_is_analysed_before_the_others() {
    let f = fake(20);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    let files: Vec<String> = (0..8).map(|n| format!("/c{n}.mp4")).collect();
    a.keep_project(&files.iter().map(|p| (p.clone(), opts(50.0))).collect::<Vec<_>>());
    for p in &files[6..] {
        let _ = a.get(p, &opts(50.0)); // the shown sequence has the last two
    }
    for p in &files {
        assert_eq!(wait(&a, p, &opts(50.0)), GyroState::Ready);
    }
    let read = f.read.lock().clone();
    assert_eq!(read.len(), 8, "each file once");
    for p in &files[6..] {
        assert!(read.iter().position(|r| r == p) < Some(4), "behind the other sequences: {read:?}");
    }
}

/// A dragged slider changes the project with every value: only values still in it are analysed.
#[test]
fn values_a_slider_passed_over_are_not_analysed() {
    let f = fake(30);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    let runs = |s: f64| (vec![("/a.mp4".to_string(), opts(s))], opts(s));
    for n in 0..10 {
        let (project, o) = runs(50.0 + f64::from(n));
        a.keep_project(&project);
        let _ = a.get("/a.mp4", &o); // playback asks for the shown value
    }
    assert_eq!(wait(&a, "/a.mp4", &opts(59.0)), GyroState::Ready);
    std::thread::sleep(Duration::from_millis(200));
    assert!(f.runs.load(std::sync::atomic::Ordering::SeqCst) <= 3, "one drag ran an analysis per value");
}

#[test]
fn another_clips_smoothing_of_the_same_file_does_not_count_as_ready() {
    let f = fake(100);
    let a = GyroAnalyses::new(Backend(Arc::clone(&f)));
    a.prepare("/a.mp4", &opts(50.0));
    assert_eq!(wait(&a, "/a.mp4", &opts(50.0)), GyroState::Ready);
    let s = a.ready_within("/a.mp4", &opts(80.0), Duration::ZERO);
    assert!(matches!(s, GyroState::Analysing(_)), "the second clip's own smoothing is not there yet: {s:?}");
}

#[test]
fn a_canceled_analysis_is_not_ready() {
    let a = GyroAnalyses::new(Backend(fake(100)));
    a.prepare("/a.mp4", &opts(50.0));
    a.cancel("/a.mp4", &opts(50.0));
    let s = a.ready_within("/a.mp4", &opts(50.0), Duration::ZERO);
    assert_ne!(s, GyroState::Ready);
    assert_eq!(a.state("/a.mp4", &opts(50.0)), GyroState::Idle, "asking does not start it again");
}
