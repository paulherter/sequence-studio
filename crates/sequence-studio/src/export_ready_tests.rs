//! An export never writes a picture without an effect that is switched on: real files go through the app's own export set-up
//! (the queue and the sources the sheet and the Edit API use), and the finished file is measured.

use crate::export::setup;
use crate::export::tests::ffmpeg_tool;
use crate::probe::FfmpegProbe;
use sq_app_hosts::ExportSnapshot;
use sq_core_masks::stabilize_effect::StabilizerMethod;
use sq_core_model::{
    AnimatedProperty, Clip, ClipEffect, ColorEffect, LUTRef, MediaRef, SequenceFormat, Timeline, Track, TrackKind,
};
use sq_core_time::{Id, RandomIds, Time, TimeRange};
use sq_export::core::preset::ExportPreset;
use sq_export::core::queue::{ExportJob, ExportJobState};
use sq_export::core::settings::{ExportSettings, VideoCodec};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const W: usize = 320;
const H: usize = 180;
const FRAMES: usize = 40;
const SEQUENCE: Id = Id::from_u128(1);

/// The camera's place in frame `n`: a hand shake of up to 9 pixels, a new direction every frame.
fn shake(n: usize) -> (i64, i64) {
    let t = n as f64;
    ((6.0 * (t * 1.9).sin() + 3.0 * (t * 2.7).cos()).round() as i64, (7.0 * (t * 2.3).sin()).round() as i64)
}

/// A picture with detail everywhere that repeats nowhere near the shake's size.
fn scene(x: i64, y: i64) -> u8 {
    let (a, b) = (x as f64, y as f64);
    let v =
        128.0 + 45.0 * (a / 9.0 + b / 31.0).sin() + 40.0 * (b / 7.0 - a / 43.0).sin() + 30.0 * (a * b / 700.0).sin();
    v.clamp(0.0, 255.0) as u8
}

/// A shaky recording of a still scene.
fn shaky_clip(tool: &Path, dir: &Path) -> PathBuf {
    let mut raw = Vec::with_capacity(W * H * FRAMES);
    for n in 0..FRAMES {
        let (dx, dy) = shake(n);
        for y in 0..H as i64 {
            raw.extend((0..W as i64).map(|x| scene(x + dx + 100, y + dy + 100)));
        }
    }
    let (source, out) = (dir.join("shaky.gray"), dir.join("shaky.mp4"));
    assert!(std::fs::write(&source, raw).is_ok());
    let made = std::process::Command::new(tool)
        .args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "gray", "-s", "320x180", "-r", "25", "-i"])
        .arg(&source)
        .args(["-c:v", "mpeg4", "-q:v", "2", "-pix_fmt", "yuv420p"])
        .arg(&out)
        .status();
    assert!(made.is_ok_and(|s| s.success()), "the test clip was not made");
    out
}

/// Every frame of `file` as 8-bit gray.
fn gray_frames(tool: &Path, file: &Path) -> Vec<Vec<u8>> {
    let out = std::process::Command::new(tool)
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output();
    let bytes = out.map(|o| o.stdout).unwrap_or_default();
    bytes.as_chunks::<{ W * H }>().0.iter().map(|f| f.to_vec()).collect()
}

/// How far the picture moved from `a` to `b`, in whole pixels (the shift with the smallest difference).
fn shift(a: &[u8], b: &[u8]) -> (i64, i64) {
    const REACH: i64 = 20;
    let mut best = (u64::MAX, (0, 0));
    for dy in -REACH..=REACH {
        for dx in -REACH..=REACH {
            let mut sum = 0u64;
            for y in (30..H as i64 - 30).step_by(4) {
                for x in (30..W as i64 - 30).step_by(4) {
                    let p = a[(y * W as i64 + x) as usize];
                    let q = b[((y + dy) * W as i64 + x + dx) as usize];
                    sum += u64::from(p.abs_diff(q));
                }
            }
            best = best.min((sum, (dx, dy)));
        }
    }
    best.1
}

/// The mean camera movement per frame of a file, in pixels.
fn movement(tool: &Path, file: &Path) -> f64 {
    let frames = gray_frames(tool, file);
    assert!(frames.len() >= FRAMES - 1, "only {} frames in {}", frames.len(), file.display());
    let steps: Vec<f64> = frames
        .windows(2)
        .map(|w| {
            let (dx, dy) = shift(&w[0], &w[1]);
            (dx as f64).hypot(dy as f64)
        })
        .collect();
    steps.iter().sum::<f64>() / steps.len() as f64
}

struct Bench {
    tool: PathBuf,
    dir: PathBuf,
    media: MediaRef,
}

impl Bench {
    /// `None` without an ffmpeg command line.
    fn new(name: &str) -> Option<Bench> {
        let tool = ffmpeg_tool()?;
        let dir = std::env::temp_dir().join(format!("sq-export-ready-{name}-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let path = shaky_clip(&tool, &dir);
        let mut media = match FfmpegProbe::default().probe_in(&path, &dir) {
            Ok(m) => m,
            Err(e) => panic!("the test clip cannot be read: {e:?}"),
        };
        media.id = Id::from_u128(100);
        Some(Bench { tool, dir, media })
    }

    fn clip(&self) -> Clip {
        let source = TimeRange::new(Time::ZERO, Time::new(FRAMES as i64, 25));
        Clip::new(Id::from_u128(10), "walk", self.media.id, TrackKind::Video, source, Time::ZERO)
    }

    /// The clip with a Stabilizer just put on: nothing is analyzed.
    fn stabilized(&self, method: StabilizerMethod) -> Clip {
        let mut clip = self.clip();
        let Some(mut e) = ClipEffect::make(Id::from_u128(20), ClipEffect::STABILIZE_KIND) else {
            panic!("no Stabilizer effect")
        };
        e.parameters.insert(ClipEffect::STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(method as i64 as f64));
        clip.effects.push(e);
        clip
    }

    fn timeline(id: Id, clip: Clip) -> Timeline {
        let mut track = Track::new(Id::from_u128(id.as_u128() + 900), TrackKind::Video);
        track.set_clips(vec![clip]);
        let mut format = SequenceFormat::new(Time::new(1, 25));
        (format.width, format.height) = (W as i64, H as i64);
        Timeline::new(id, "walk", format, vec![track])
    }

    fn settings() -> ExportSettings {
        let found = ExportPreset::all()
            .into_iter()
            .map(|p| p.settings())
            .find(|s| s.video.codec == VideoCodec::H264 && s.audio_only.is_none() && s.frame_output.is_none());
        let Some(mut s) = found else { panic!("no H.264 preset") };
        (s.video.width, s.video.height) = (W as i64, H as i64);
        s.video.frame_duration = Time::new(1, 25);
        s.video.hardware_encoding = false;
        s.audio.enabled = false;
        s
    }

    /// Exports `timelines[0]` the way the sheet and the Edit API do. Returns the end and every progress value on the way.
    fn export(&self, name: &str, timelines: Vec<Timeline>) -> (ExportJobState, Vec<f64>) {
        let app = setup();
        let snapshot = ExportSnapshot {
            timelines: timelines.into(),
            media: vec![self.media.clone()].into(),
            use_proxies_for_export: false,
        };
        let (settings, make) = (Self::settings(), Arc::clone(&app.make_sources));
        let for_job = settings.clone();
        let sources = Arc::new(move || make(&snapshot, SEQUENCE, &for_job));
        let updates = app.queue.updates();
        let job = ExportJob::new(Id::from_u128(7), name, settings, self.dir.join("out"), sources);
        let id = app.queue.enqueue(job);
        app.queue.run_all();
        let Some(status) = app.queue.status(id) else { panic!("the job is gone") };
        (status.state, updates.try_iter().map(|s| s.progress).collect())
    }

    fn file(&self, name: &str, timelines: Vec<Timeline>) -> PathBuf {
        match self.export(name, timelines).0 {
            ExportJobState::Done(file) => file,
            other => panic!("export {name} ended as {other:?}"),
        }
    }

    /// The export fails with a text that names the clip and `why`, and no file is left.
    fn refused(&self, name: &str, clip: Clip, why: &str) {
        let (end, _) = self.export(name, vec![Self::timeline(SEQUENCE, clip)]);
        let ExportJobState::Failed(text) = end else { panic!("export {name} ended as {end:?}") };
        assert!(text.contains("walk") && text.contains(why), "{text}");
        let left: Vec<_> = std::fs::read_dir(self.dir.join("out")).into_iter().flatten().flatten().collect();
        assert!(left.is_empty(), "files left: {left:?}");
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_clip_stabilized_a_moment_ago_is_steady_in_the_file() {
    let Some(b) = Bench::new("steady") else { return };
    let shaky = movement(&b.tool, &b.file("plain", vec![Bench::timeline(SEQUENCE, b.clip())]));
    let (end, progress) = b.export("steady", vec![Bench::timeline(SEQUENCE, b.stabilized(StabilizerMethod::Standard))]);
    let ExportJobState::Done(file) = end else { panic!("ended as {end:?}") };
    let steady = movement(&b.tool, &file);
    sq_os::errln!("movement per frame: without {shaky:.2} px, with the Stabilizer {steady:.2} px");
    assert!(shaky > 5.0, "the clip does not shake: {shaky:.2} px");
    assert!(steady < shaky * 0.35, "the file still shakes: {steady:.2} px against {shaky:.2} px without the effect");
    assert!(progress.is_sorted(), "progress goes back: {progress:?}");
}

#[test]
fn a_nested_clip_on_a_locked_track_is_steady_in_the_file() {
    let Some(b) = Bench::new("nested") else { return };
    let inner = Id::from_u128(2);
    let outer = |clip: Clip| {
        let mut nest = b.clip();
        nest.id = Id::from_u128(30);
        nest.media = inner;
        nest.sequence = Some(inner);
        let mut inside = Bench::timeline(inner, clip);
        inside.tracks[0].is_locked = true;
        vec![Bench::timeline(SEQUENCE, nest), inside]
    };
    let shaky = movement(&b.tool, &b.file("plain", outer(b.clip())));
    let steady = movement(&b.tool, &b.file("steady", outer(b.stabilized(StabilizerMethod::Standard))));
    assert!(shaky > 5.0 && steady < shaky * 0.35, "{steady:.2} px against {shaky:.2} px without the effect");
}

#[test]
fn a_gyroflow_clip_that_cannot_be_analyzed_ends_the_export_before_a_file_is_written() {
    let Some(b) = Bench::new("gyro") else { return };
    // Not the user's own cache folder.
    sq_analysis::analysis_cache_location::AnalysisCacheLocation::configure(Some(b.dir.join("cache")));
    b.refused("gyro", b.stabilized(StabilizerMethod::Gyroflow), "Stabilizer");
}

#[test]
fn a_look_whose_lut_file_is_gone_ends_the_export_before_a_file_is_written() {
    use sq_core_color::ClipGradeExt;
    let Some(b) = Bench::new("lut") else { return };
    let mut clip = b.clip();
    let gone = b.dir.join("gone.cube").to_string_lossy().into_owned();
    let mut grade = clip.color();
    grade.edit_effects(|e| {
        if e.is_empty() {
            e.push(ColorEffect::new(1, Some(LUTRef::Automatic)));
        }
        e[0].creative.look = Some(LUTRef::File { path: gone });
    });
    clip.set_color(&grade, None, &mut RandomIds);
    b.refused("lut", clip, "gone.cube");
}

/// The engine draws no Magic Mask, in the monitor either: the file shows what the monitor shows.
#[test]
fn a_magic_mask_does_not_keep_the_file_from_being_written() {
    use sq_core_masks::masks::ClipMasksExt;
    let Some(b) = Bench::new("magic") else { return };
    let mut clip = b.clip();
    clip.set_masks(vec![sq_core_model::ClipMask::make_magic(Id::from_u128(40), "Mask 1", Vec::new())]);
    let file = b.file("magic", vec![Bench::timeline(SEQUENCE, clip)]);
    assert!(std::fs::metadata(file).is_ok_and(|m| m.len() > 0));
}
