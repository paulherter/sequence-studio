use super::*;
use sq_analysis::stabilization_analyzing::{Progress, StabilizationError};
use sq_core_masks::stabilizer::{CameraMotion, StabilizationAnalysis};
use sq_core_model::{MediaFingerprint, MediaInfo, MediaRef, SequenceFormat, Track};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const TOP: Id = Id::from_u128(1);
const MEDIA: Id = Id::from_u128(100);
const CLIP: Id = Id::from_u128(10);

/// A walk that sways, over the whole range; or no answer.
struct Fake {
    fails: bool,
    runs: Arc<AtomicUsize>,
}

impl StabilizationAnalyzing for Fake {
    fn analyze(
        &self,
        range: TimeRange,
        w: i64,
        h: i64,
        progress: Progress<'_>,
        cancel: &sq_analysis::analysis_turn::CancelToken,
    ) -> Result<StabilizationAnalysis, StabilizationError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if self.fails || cancel.is_cancelled() {
            return Err(StabilizationError::Unreadable);
        }
        if let Some(p) = progress {
            p(0.5);
        }
        let fd = Time::new(1, 25);
        let n = range.duration.frame_index(fd);
        let times = (0..n).map(|i| range.start + fd * i).collect();
        let sway = |i: i64| CameraMotion { dx: 8.0 * (i as f64 * 1.9).sin(), ..CameraMotion::IDENTITY };
        Ok(StabilizationAnalysis::new(w, h, times, (0..n).map(sway).collect()))
    }
}

/// A one second clip with a Stabilizer that was just put on, in one sequence.
fn snapshot(dir: &Path) -> ExportSnapshot {
    let file = dir.join("walk.mov");
    assert!(std::fs::write(&file, b"x").is_ok());
    let mut media = MediaRef::new(MEDIA, "walk", &file.to_string_lossy(), MediaFingerprint::new(1));
    media.info = serde_json::from_value::<MediaInfo>(serde_json::json!({
        "duration": {"value": 4, "timescale": 1},
        "video": {"width": 640, "height": 360, "codec": "avc1", "bitDepth": 8, "chroma": "4:2:0",
                  "nominalFrameDuration": {"value": 1, "timescale": 25}, "isVariableFrameRate": false, "rotation": 0}
    }))
    .ok();
    let source = TimeRange::new(Time::ZERO, Time::seconds(1));
    let mut clip = Clip::new(CLIP, "walk", MEDIA, TrackKind::Video, source, Time::ZERO);
    clip.effects.extend(ClipEffect::make(Id::from_u128(20), ClipEffect::STABILIZE_KIND));
    let mut track = Track::new(Id::from_u128(900), TrackKind::Video);
    track.set_clips(vec![clip]);
    let timeline = Timeline::new(TOP, "top", SequenceFormat::new(Time::new(1, 25)), vec![track]);
    ExportSnapshot { timelines: vec![timeline].into(), media: vec![media].into(), use_proxies_for_export: false }
}

struct Run {
    result: Result<Option<Vec<Timeline>>, ExportError>,
    analyses: usize,
    progress: Vec<f64>,
}

fn run(s: &ExportSnapshot, range: TimeRange, fails: bool, cancel: &CancelToken) -> Run {
    let runs = Arc::new(AtomicUsize::new(0));
    let (gyro, count) = (GyroEngine::new(), Arc::clone(&runs));
    let deps = ReadyDeps {
        analyzer: &move |_| Box::new(Fake { fails, runs: Arc::clone(&count) }),
        gyro: &gyro,
        missing_luts: &|_, _| Vec::new(),
        cache: None,
    };
    let mut progress = Vec::new();
    let result = make_ready(s, TOP, range, &deps, cancel, &mut |p| progress.push(p));
    Run { result, analyses: runs.load(Ordering::SeqCst), progress }
}

fn whole() -> TimeRange {
    TimeRange::new(Time::ZERO, Time::seconds(1))
}

fn edit(s: &mut ExportSnapshot, f: impl FnOnce(&mut Track)) {
    f(&mut s.timelines[0].tracks[0]);
}

#[test]
fn a_missing_analysis_is_finished_and_written_into_the_exported_clip_only_once() {
    let dir = crate::test_rig::unique_dir("sq-export-ready-once");
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = snapshot(&dir);
    let first = run(&s, whole(), false, &CancelToken::new());
    let timelines = first.result.unwrap().expect("the clip changed");
    let effect = |t: &Timeline| t.tracks[0].clip(CLIP).unwrap().effect_of_kind(ClipEffect::STABILIZE_KIND).cloned();
    assert!(effect(&timelines[0]).unwrap().stabilize_is_analysed());
    assert!(!effect(&s.timelines[0]).unwrap().stabilize_is_analysed(), "the project itself is not touched");
    assert_eq!(first.analyses, 1);
    assert!(first.progress.is_sorted() && first.progress.last() == Some(&1.0), "{:?}", first.progress);
    // Ready: the export runs on exactly what it was given, without a word of progress.
    s.timelines = timelines.into();
    let second = run(&s, whole(), false, &CancelToken::new());
    assert!(matches!(second.result, Ok(None)) && second.analyses == 0 && second.progress.is_empty());
    // Trimmed longer than what was measured: measured again.
    edit(&mut s, |t| {
        t.map_clips_keeping_timing(|c| {
            let mut c = c.clone();
            c.source.duration = Time::seconds(3);
            c
        })
    });
    let long = run(&s, whole(), false, &CancelToken::new());
    assert!(matches!(long.result, Ok(Some(_))) && long.analyses == 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_analysis_names_the_clip_and_a_cancel_is_a_cancel() {
    let dir = crate::test_rig::unique_dir("sq-export-ready-fail");
    std::fs::create_dir_all(&dir).unwrap();
    let s = snapshot(&dir);
    let Err(ExportError::Other(why)) = run(&s, whole(), true, &CancelToken::new()).result else {
        panic!("no error");
    };
    assert!(why.contains("walk") && why.contains("Stabilizer analysis failed"), "{why}");
    let stopped = CancelToken::new();
    stopped.cancel();
    assert_eq!(run(&s, whole(), false, &stopped).result, Err(ExportError::Cancelled));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_what_the_export_shows_is_asked_for() {
    let dir = crate::test_rig::unique_dir("sq-export-ready-shown");
    std::fs::create_dir_all(&dir).unwrap();
    let quiet = |s: &ExportSnapshot, range| {
        let r = run(s, range, true, &CancelToken::new());
        assert!(matches!(r.result, Ok(None)) && r.analyses == 0);
    };
    let s = snapshot(&dir);
    quiet(&s, TimeRange::new(Time::seconds(2), Time::seconds(1)));
    let mut hidden = s.clone();
    edit(&mut hidden, |t| t.is_visible = false);
    quiet(&hidden, whole());
    let mut off = s.clone();
    edit(&mut off, |t| t.map_clips_keeping_timing(|c| Clip { is_enabled: false, ..c.clone() }));
    quiet(&off, whole());
    let mut effect_off = s.clone();
    edit(&mut effect_off, |t| {
        t.map_clips_keeping_timing(|c| {
            let mut c = c.clone();
            c.effects[0].enabled = false;
            c
        })
    });
    quiet(&effect_off, whole());
    std::fs::remove_dir_all(&dir).unwrap();
}
