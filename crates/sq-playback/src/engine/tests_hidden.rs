// SPDX-License-Identifier: GPL-3.0-or-later
//! Clips nobody can see are not decoded, graded or drawn, and leaving them out never changes the picture.

use super::testkit::{FileLog, Rig, clip, id, timeline};
use sq_core_edit::playback::PlaybackRate;
use sq_core_effects::evaluation::{LayerHooks, LayerRequest, TimelineEvaluation};
use sq_core_model::{SequenceFormat, Timeline, VideoTrackInfo};
use sq_core_time::{Time, TimeRange, Vec2};
use sq_frame::sqframe::{SQFrame, SQFrameColorSpace, SQFramePixelFormat};
use sq_gpu::gpu::Gpu;
use sq_render::program::{CpuPlanes, Inputs, LayerSource, ProgramCompositor, RenderOptions, Source, WarpMap};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const W: usize = 64;
const H: usize = 36;

/// A grey-noise NV12 picture around `base`.
fn picture(base: u8) -> SQFrame {
    let mut bytes = vec![128u8; W * H * 3 / 2];
    for (i, b) in bytes.iter_mut().take(W * H).enumerate() {
        *b = base.wrapping_add((i * 7 % 23) as u8);
    }
    let pts = Time::new(0, 25);
    SQFrame::new(
        W,
        H,
        SQFramePixelFormat::Nv12,
        SQFrameColorSpace::Rec709,
        pts,
        Arc::new(CpuPlanes { bytes: bytes.into() }),
    )
}

fn info() -> VideoTrackInfo {
    VideoTrackInfo { width: W as i64, height: H as i64, ..super::testkit::track_info() }
}

fn two_clips() -> Timeline {
    let mut tl = timeline(vec![vec![clip(10, id(1), 0, 0, 2)], vec![clip(11, id(2), 0, 0, 2)]]);
    tl.format = SequenceFormat { width: W as i64, height: H as i64, ..tl.format };
    tl
}

/// The linear picture of `requests`; the upper clip is warped with `map`.
fn linear(gpu: &Arc<Gpu>, requests: &[LayerRequest], tl: &Timeline, map: Option<&Arc<WarpMap>>) -> Vec<u8> {
    let source = |l: &LayerRequest| {
        LayerSource::Media(Source {
            media: l.media,
            index: 0,
            frame: picture(if l.media == id(1) { 200 } else { 60 }),
            info: info(),
            proxy: false,
            divisor: 1,
            gyro: map.filter(|_| l.media == id(2)).cloned(),
        })
    };
    let grade = |_: &LayerRequest| None;
    let inputs = Inputs { grade: &grade, split: None, mattes: None, source: &source };
    let mut comp = ProgramCompositor::new(gpu).expect("compositor");
    let frame = comp.render(requests, &tl.format, &RenderOptions::default(), &inputs).expect("render");
    comp.download_linear(&frame, None).expect("download").0
}

/// `map` moved by a share of the picture: a strip on one side samples outside the source.
fn shifted(by: f32) -> Arc<WarpMap> {
    let mut m = WarpMap::identity(32, 18);
    for t in &mut m.texels {
        t[0] += by;
    }
    Arc::new(m)
}

/// The map of a camera shake at the strongest smoothing, no zoom to hide the edges, the frame shown three times as wide:
/// real Gyroflow output, so also its texels without a source position.
fn strongest_smoothing() -> Option<Arc<WarpMap>> {
    let dir = std::env::temp_dir().join(format!("sq-hidden-gyro-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("shaky.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x180:r=30", "-c:v", "mpeg4"])
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        return None;
    }
    let mut csv = String::from(
        "GYROFLOW IMU LOG\nversion,1.1\nid,sqtest\ntscale,0.001\ngscale,0.001\nascale,0.001\nt,gx,gy,gz,ax,ay,az\n",
    );
    for t in 0..2000 {
        let g = (3000.0 * (f64::from(t) * 0.02).sin()).round();
        csv.push_str(&format!("{t},{g},{g},{g},0,0,1000\n"));
    }
    std::fs::write(dir.join("shaky.gcsv"), csv).expect("sidecar");
    let file = sq_gyroflow::GyroFile::open(&path).expect("open");
    file.set_options(sq_core_masks::GyroflowOptions {
        smoothness: 100.0,
        zoom_limit: 100.0,
        field_of_view: 300.0,
        ..Default::default()
    });
    file.recompute().expect("recompute");
    let map = file.warp_map(500_000).expect("map");
    let _ = std::fs::remove_dir_all(dir);
    Some(Arc::new(map))
}

/// What the stabiliser leaves free is opaque black, not a hole: the lower clip never shows there, so a stabilised clip
/// covers like any other (`LayerOcclusion`). Turns red when free edges become transparent.
#[test]
fn the_free_edge_of_a_stabilised_clip_is_black_whether_the_lower_clip_is_drawn_or_not() {
    let Ok(gpu) = Gpu::new() else {
        sq_os::skip_test!("skipped: no GPU adapter");
    };
    let tl = two_clips();
    let all = tl.video_layers(Time::ZERO, &|_| None, &LayerHooks::plain(), None);
    assert_eq!(all.len(), 2);
    let mut unknown = WarpMap::identity(32, 18);
    unknown.texels.iter_mut().step_by(3).for_each(|t| t[2] = 0.0);
    let mut maps = vec![
        ("identity", shifted(0.0)),
        ("30 % right", shifted(0.3)),
        ("30 % left", shifted(-0.3)),
        ("no source position", Arc::new(unknown)),
    ];
    let strongest = strongest_smoothing();
    assert!(strongest.is_some() || !cfg!(target_os = "linux"), "needs the ffmpeg command");
    if let Some(m) = strongest {
        let free =
            m.texels.iter().filter(|t| t[2] < 0.5 || !(0.0..=1.0).contains(&t[0]) || !(0.0..=1.0).contains(&t[1]));
        assert!(free.count() > m.texels.len() / 4, "the map leaves the source");
        maps.push(("strongest smoothing", m));
    }
    for (name, map) in &maps {
        for (scale, rotation) in [(1.0, 0.0), (1.7, 0.0), (3.0, 20.0), (3.0, -90.0)] {
            let mut all = all.clone();
            all[1].transform.scale = Vec2::new(scale, scale);
            all[1].transform.rotation = rotation;
            let both = linear(&gpu, &all, &tl, Some(map));
            let cover = linear(&gpu, &all[1..], &tl, Some(map));
            assert!(both == cover, "{name}, scale {scale}, rotation {rotation}: the lower clip shows");
        }
    }
    // The check sees a lower clip where there is one.
    let mut small = all.clone();
    small[1].transform.scale = Vec2::new(0.5, 0.5);
    assert!(linear(&gpu, &small, &tl, None) != linear(&gpu, &small[1..], &tl, None));
}

// MARK: The engine

/// `clip` drawn large enough that its 16x16 picture fills the 64x36 frame; `from` and `len` in frames.
fn filling(n: u128, media: u128, from: i64, len: i64) -> sq_core_model::Clip {
    let at = Time::new(from, 25);
    let range = TimeRange::new(at, Time::new(len, 25));
    let mut c = sq_core_model::Clip::new(id(n), "c", id(media), sq_core_model::TrackKind::Video, range, at);
    c.animation.scale.value = Vec2::new(4.0, 4.0);
    c
}

/// A rig with a lower file (1) and a cover file (2), both 100 frames.
fn rig(skips: bool, gpu: Option<Arc<Gpu>>) -> (Rig, Arc<FileLog>, Arc<FileLog>) {
    let rig = Rig::new(move |d| {
        d.skips_hidden = skips;
        d.gpu = gpu;
    });
    let lower = rig.opener.add("lower.mov", 100, Duration::from_millis(2));
    let cover = rig.opener.add("cover.mov", 100, Duration::from_millis(2));
    rig.media(&[(id(1), "lower.mov"), (id(2), "cover.mov")]);
    (rig, lower, cover)
}

fn decoded_in(log: &FileLog, frames: std::ops::Range<usize>) -> usize {
    frames.filter(|f| log.ranges().iter().any(|(a, b)| (*a..=*b).contains(f))).count()
}

fn play_to_the_end(rig: &Rig) {
    rig.wait("the first picture", |e| e.is_frame_settled());
    rig.handle.play(PlaybackRate::FORWARD);
    rig.wait("playback has begun", |e| e.position() > Time::new(5, 25));
    rig.wait("the end", |e| e.state().rate().is_paused());
}

#[test]
fn a_clip_under_a_full_picture_is_not_decoded_while_playing() {
    for skips in [false, true] {
        let (rig, lower, cover) = rig(skips, None);
        rig.handle
            .set_timeline(timeline(vec![vec![filling(10, 1, 0, 75)], vec![filling(11, 2, 0, 75)]]), HashMap::new());
        play_to_the_end(&rig);
        assert_eq!(decoded_in(&cover, 0..75), 75);
        // The first frames may be decoded: until the cover has its picture both clips are drawn.
        let n = decoded_in(&lower, 25..75);
        assert_eq!(n, if skips { 0 } else { 50 }, "skips {skips}: lower ranges {:?}", lower.ranges());
        assert_eq!(rig.handle.query(|e| e.hidden_layers()), Some(usize::from(skips)));
    }
}

#[test]
fn the_lower_clip_is_ready_when_the_cover_ends() {
    let (rig, lower, _) = rig(true, None);
    rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 90)], vec![filling(11, 2, 0, 50)]]), HashMap::new());
    play_to_the_end(&rig);
    let s = rig.handle.status();
    assert!(decoded_in(&lower, 50..90) == 40, "{:?}", lower.ranges());
    assert_eq!(decoded_in(&lower, 25..40), 0, "{:?}", lower.ranges());
    assert_eq!((s.skipped_frames, s.late_frames), (0, 0), "{s:?}");
}

#[test]
fn a_gap_of_one_frame_in_the_cover_shows_the_lower_clip_in_time() {
    let rig = Rig::new(|_| {});
    // A decode takes 150 ms: asked for at the gap it would come frames late.
    let lower = rig.opener.add("lower.mov", 100, Duration::from_millis(150));
    rig.opener.add("cover.mov", 100, Duration::from_millis(2));
    rig.media(&[(id(1), "lower.mov"), (id(2), "cover.mov")]);
    let covers = vec![filling(11, 2, 0, 41), filling(12, 2, 42, 40)];
    rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 80)], covers]), HashMap::new());
    rig.wait("the first picture", |e| e.is_frame_settled());
    rig.handle.play(PlaybackRate::FORWARD);
    rig.wait("the gap is seen ahead", |e| e.next_opening() == Some(41) && e.position() < Time::new(36, 25));
    rig.wait("the end", |e| e.state().rate().is_paused());
    let s = rig.handle.status();
    assert_eq!(decoded_in(&lower, 41..42), 1, "{:?}", lower.ranges());
    assert_eq!((s.skipped_frames, s.late_frames), (0, 0), "{s:?}");
}

#[test]
fn a_cover_without_a_picture_hides_nothing() {
    let rig = Rig::new(|_| {});
    let lower = rig.opener.add("lower.mov", 100, Duration::from_millis(2));
    rig.opener.add_silent("cover.mov", 100);
    rig.media(&[(id(1), "lower.mov"), (id(2), "cover.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 75)], vec![filling(11, 2, 0, 75)]]), HashMap::new());
    let log = Arc::clone(&lower);
    rig.wait("the lower clip is decoded", move |_| decoded_in(&log, 0..1) == 1);
    assert_eq!(rig.handle.query(|e| e.hidden_layers()), Some(0));
}

#[test]
fn a_cover_that_leaves_room_or_shines_through_hides_nothing() {
    let changes: [fn(&mut sq_core_model::Clip); 3] = [
        |c| c.animation.scale.value = Vec2::new(3.9, 3.9),
        |c| c.animation.opacity.value = 0.99,
        |c| c.animation.rotation.value = 1.0,
    ];
    for change in changes {
        let (rig, _, _) = rig(true, None);
        let mut cover = filling(11, 2, 0, 75);
        change(&mut cover);
        rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 75)], vec![cover]]), HashMap::new());
        rig.wait("the picture", |e| e.is_frame_settled());
        assert_eq!(rig.handle.query(|e| e.hidden_layers()), Some(0));
    }
}

#[test]
fn the_paused_picture_is_the_same_with_and_without_the_hidden_clip() {
    let Ok(gpu) = Gpu::new() else {
        sq_os::skip_test!("skipped: no GPU adapter");
    };
    let picture = |skips: bool, frame: i64| {
        let (rig, _, _) = rig(skips, Some(Arc::clone(&gpu)));
        let covers = vec![filling(11, 2, 0, 41), filling(12, 2, 42, 40)];
        rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 80)], covers]), HashMap::new());
        rig.wait("the first picture", |e| e.is_picture_settled());
        rig.handle.seek(Time::new(frame, 25));
        rig.wait("the paused picture", move |e| e.is_picture_settled() && e.position() == Time::new(frame, 25));
        let hidden = rig.handle.query(|e| e.hidden_layers()).unwrap_or(0);
        let shown = rig.handle.latest_shown().expect("shown");
        let pixels = gpu.read_texture(&shown.frame.as_ref().expect("a composite").planes[0]).expect("read");
        (pixels, hidden)
    };
    for frame in [0, 30, 40, 41, 42, 60] {
        let (all, none_hidden) = picture(false, frame);
        let (some, hidden) = picture(true, frame);
        assert_eq!((none_hidden, hidden), (0, usize::from(frame != 41)), "frame {frame}");
        assert!(all == some, "frame {frame} differs");
    }
}

/// Playing works on a layer at the size it is shown at; Pause on that frame draws it as if it had never played, also when the
/// monitor is as large as the sequence.
#[test]
fn pausing_draws_the_exact_picture_at_any_monitor_size() {
    let Ok(gpu) = Gpu::new() else {
        sq_os::skip_test!("skipped: no GPU adapter");
    };
    let picture = |view: Option<(u32, u32)>, at: Option<Time>| {
        let (rig, _, _) = rig(true, Some(Arc::clone(&gpu)));
        if let Some((w, h)) = view {
            rig.handle.set_view_size(w, h);
        }
        rig.handle.set_timeline(timeline(vec![vec![filling(10, 1, 0, 80)]]), HashMap::new());
        rig.wait("the first picture", |e| e.is_picture_settled());
        if let Some(t) = at {
            rig.handle.seek(t);
            rig.wait("the paused picture", move |e| e.is_picture_settled() && e.position() == t);
        } else {
            rig.handle.play(PlaybackRate::FORWARD);
            rig.wait("playback has begun", |e| e.position() > Time::new(5, 25));
            rig.handle.pause();
            rig.wait("the paused picture", |e| e.state().rate().is_paused() && e.is_picture_settled());
        }
        let at = rig.handle.query(|e| e.position()).expect("a position");
        let shown = rig.handle.latest_shown().expect("shown");
        (at, gpu.read_texture(&shown.frame.as_ref().expect("a composite").planes[0]).expect("read"))
    };
    for view in [None, Some((64, 36)), Some((40, 24))] {
        let (at, played) = picture(view, None);
        assert!(played == picture(None, Some(at)).1, "view {view:?}: another paused picture at {at:?}");
    }
}
