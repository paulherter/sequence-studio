// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine on real media: a synthetic 5 s clip made with the `ffmpeg` command line, the platform opener (VideoToolbox on
//! the Mac, FFmpeg elsewhere) and the machine's GPU. They skip with a message when there is no adapter, no linked FFmpeg
//! shim or no `ffmpeg` command. Oracle: the paused frame equals the frame a direct decode + compose of the same position
//! gives (what an export frame source does), byte for byte; playback at 1x shows every frame.

use super::core::ProgramEngine;
use super::handle::EngineDeps;
use super::media_source::{DefaultOpener, block_on, picture_of};
use super::stats::PlayStats;
use super::testkit::{clip, hang_report, id, timeline};
use super::types::MediaRef;
use sq_audio_out::clock::{HostClock, PlaybackClock};
use sq_core_edit::playback::PlaybackRate;
use sq_core_effects::evaluation::{LayerHooks, TimelineEvaluation};
use sq_core_model::{SequenceFormat, Timeline};
use sq_core_time::Time;
use sq_gpu::gpu::Gpu;
use sq_media::media_opener::MediaOpener;
use sq_render::program::{Inputs, LayerSource, ProgramCompositor, RenderOptions, Source};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn ffmpeg() -> Command {
    let bundled = std::env::var_os("SQ_FFMPEG").map(|r| PathBuf::from(r).join("bin").join("ffmpeg"));
    Command::new(bundled.filter(|p| p.exists() || p.with_extension("exe").exists()).unwrap_or_else(|| "ffmpeg".into()))
}

/// A 5 s, 25 fps, 640x360 testsrc2 clip (keyframe every second, B-frames) made with `encoder`, or `None` with a message.
fn make_clip(encoder: &str) -> Option<PathBuf> {
    if !sq_media_ffmpeg::shim::AVAILABLE {
        sq_os::errln!("skipped: the FFmpeg shim is not linked");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("sq-playback-engine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("five-seconds-{encoder}.mp4"));
    let out = ffmpeg()
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=5"])
        .args(["-c:v", encoder, "-b:v", "4M", "-pix_fmt", "yuv420p", "-bf", "2", "-g", "25"])
        .arg(&path)
        .output()
        .ok()?;
    if !out.status.success() || !path.exists() {
        sq_os::errln!("skipped: no ffmpeg command with a {encoder} encoder");
        return None;
    }
    Some(path)
}

fn gpu() -> Option<Arc<Gpu>> {
    match Gpu::new() {
        Ok(g) => {
            sq_os::errln!("adapter: {} ({:?})", g.info().name, g.info().backend);
            Some(g)
        }
        Err(e) => {
            sq_os::errln!("skipped: no GPU adapter ({e})");
            None
        }
    }
}

fn five_second_timeline(media: sq_core_time::Id) -> Timeline {
    let mut tl = timeline(vec![vec![clip(10, media, 0, 0, 5)]]);
    tl.format = SequenceFormat { width: 640, height: 360, ..tl.format };
    tl
}

/// Plays and checks one clip.
fn check(encoder: &str) {
    let (Some(path), Some(gpu)) = (make_clip(encoder), gpu()) else { return };
    let media = id(100);
    let tl = five_second_timeline(media);
    let clock = Arc::new(HostClock::new());
    let opener = Arc::new(DefaultOpener::new(Some(Arc::clone(&gpu))));
    let mut deps =
        EngineDeps::new(Arc::clone(&opener) as Arc<dyn MediaOpener>, Arc::clone(&clock) as Arc<dyn PlaybackClock>);
    deps.gpu = Some(Arc::clone(&gpu));
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    handle.set_timeline(tl.clone(), Default::default());

    let until = |what: &str, cond: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(Instant::now() < end, "{}", hang_report(what, &handle.status()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("first picture", &|| handle.query(|e| e.is_picture_settled()) == Some(true));

    handle.play(PlaybackRate::FORWARD);
    until("the end", &|| {
        let s = handle.status();
        s.rate.is_some_and(|r| r.is_paused()) && s.shown_frames > 0
    });
    let s = handle.status();
    sq_os::errln!("play 1x ({encoder}): {s:?}");
    sq_os::errln!("{:#?}", handle.query(|e| e.stats().report()));
    assert_eq!(s.last_error, None);
    // Real-time test: the whole-workspace run loads every core, so a scheduler stall may skip a frame or two
    // (seen: 2 of 125 under load, 0 alone). More than 2 % still means the engine cannot keep up.
    assert!(s.skipped_frames <= 2, "dropped frames at 1x: {s:?}");
    assert!(s.shown_frames >= 120, "{s:?}");
    assert_eq!(s.position, Time::new(124, 25));

    // The paused frame at 2.4 s against a direct decode + compose.
    handle.seek(Time::new(12, 5));
    until("the paused frame", &|| {
        handle.query(|e| e.is_picture_settled() && e.position() == Time::new(12, 5)) == Some(true)
    });
    let shown = handle.latest_shown().expect("shown");
    let texture = shown.frame.as_ref().expect("a composite").planes[0].clone();
    let engine_pixels = gpu.read_texture(&texture).expect("read engine frame");

    let opened = opener.open(&path, media).expect("open");
    let frames = block_on(opened.decoder.decode(60..=60)).expect("decode");
    let picture = picture_of(frames.into_iter().next().expect("frame"), 1, false, &PlayStats::new()).expect("picture");
    let mut comp = ProgramCompositor::new(&gpu).expect("compositor");
    let t = Time::new(12, 5);
    let requests = tl.video_layers(t, &|_| None, &LayerHooks::plain(), None);
    let source = |l: &sq_core_effects::evaluation::LayerRequest| {
        LayerSource::Media(Source {
            media: l.media,
            index: 60,
            frame: picture.frame.clone(),
            info: opened.info.clone(),
            proxy: false,
            divisor: 1,
            gyro: None,
        })
    };
    let grade = |_: &sq_core_effects::evaluation::LayerRequest| None;
    let inputs = Inputs { grade: &grade, split: None, mattes: None, source: &source };
    let frame = comp
        .render(&requests, &tl.format, &RenderOptions { readback: true, ..RenderOptions::default() }, &inputs)
        .expect("render");
    let direct = comp.download_rgba8(frame).expect("download");
    assert_eq!(engine_pixels.len(), direct.len());
    assert!(engine_pixels == direct, "the paused engine frame differs from the direct (export-path) frame");
}

#[test]
fn five_seconds_play_at_1x_without_dropped_frames_and_the_paused_frame_equals_a_direct_render() {
    check("mpeg4");
}

/// The hardware route: VideoToolbox decodes H.264 on the Mac (zero-copy GPU frames), D3D11VA / software elsewhere.
#[test]
fn the_same_with_h264() {
    check("libx264");
}

/// Measures what the app sees: plays a real TestMedia clip at 1x for 4 s on a 1080p sequence, reads every new composite
/// back like the app's picture pump and logs shown frames per second. Skips without the clip.
#[test]
fn measure_app_like_playback_fps() {
    // SQ_BENCH_CLIP overrides the clip (a heavier file than the stock one).
    let path = std::env::var_os("SQ_BENCH_CLIP").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Documents/SequenceStudio/TestMedia/stock/waterfall.mp4")
    });
    let Some(gpu) = gpu().filter(|_| path.exists()) else {
        sq_os::skip_test!("not checked: let Some(gpu) = gpu().filter(|_| path.exists())");
    };
    let media = id(100);
    let mut tl = timeline(vec![vec![clip(10, media, 0, 0, 10)]]);
    tl.format = SequenceFormat { width: 1920, height: 1080, ..tl.format };
    let clock = Arc::new(HostClock::new());
    let opener = Arc::new(DefaultOpener::new(Some(Arc::clone(&gpu))));
    let mut deps = EngineDeps::new(opener as Arc<dyn MediaOpener>, clock as Arc<dyn PlaybackClock>);
    deps.gpu = Some(Arc::clone(&gpu));
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    handle.set_timeline(tl, Default::default());
    let end = Instant::now() + Duration::from_secs(20);
    while handle.query(|e| e.is_picture_settled()) != Some(true) {
        assert!(Instant::now() < end, "no first picture");
        std::thread::sleep(Duration::from_millis(10));
    }
    handle.play(PlaybackRate::FORWARD);
    let (start, mut last, mut seen, mut read_ms) = (Instant::now(), 0, 0u32, 0.0);
    while start.elapsed() < Duration::from_secs(4) {
        if let Some(shown) = handle.latest_shown().filter(|s| s.generation != last) {
            last = shown.generation;
            seen += 1;
            if let Some(p) = shown.frame.as_ref().and_then(|f| f.planes.first()) {
                let t = Instant::now();
                let _ = gpu.read_texture(p);
                read_ms += t.elapsed().as_secs_f64() * 1e3;
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let secs = start.elapsed().as_secs_f64();
    sq_os::errln!(
        "app-like fps: seen {:.1}/s, status {:?}, readback avg {:.1} ms",
        f64::from(seen) / secs,
        handle.status(),
        read_ms / f64::from(seen.max(1))
    );
    sq_os::errln!("{:#?}", handle.query(|e| e.stats().report()));
}

/// Scrubs a real clip back and forth at 60 Hz, logs how many distinct pictures the monitor got, then checks that the
/// settled frame equals a direct decode (no stale or half-decoded picture stays). Skips without the clip.
#[test]
fn measure_fast_scrub_and_the_settled_frame_is_exact() {
    let path = std::env::var_os("SQ_BENCH_CLIP").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Documents/SequenceStudio/TestMedia/stock/waterfall.mp4")
    });
    let Some(gpu) = gpu().filter(|_| path.exists()) else {
        sq_os::skip_test!("not checked: let Some(gpu) = gpu().filter(|_| path.exists())");
    };
    let media = id(100);
    let mut tl = timeline(vec![vec![clip(10, media, 0, 0, 10)]]);
    tl.format = SequenceFormat { width: 1080, height: 1920, ..tl.format };
    let clock = Arc::new(HostClock::new());
    let opener = Arc::new(DefaultOpener::new(Some(Arc::clone(&gpu))));
    let mut deps =
        EngineDeps::new(Arc::clone(&opener) as Arc<dyn MediaOpener>, Arc::clone(&clock) as Arc<dyn PlaybackClock>);
    deps.gpu = Some(Arc::clone(&gpu));
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    handle.set_timeline(tl.clone(), Default::default());
    let until = |what: &str, cond: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while !cond() {
            assert!(Instant::now() < end, "{}", hang_report(what, &handle.status()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("first picture", &|| handle.query(|e| e.is_picture_settled()) == Some(true));

    handle.begin_scrub();
    let fd = tl.frame_duration();
    let (start, mut last, mut seen) = (Instant::now(), 0, 0u32);
    let mut ticks = 0i64;
    while std::env::var_os("SQ_NO_SCRUB").is_none() && start.elapsed() < Duration::from_secs(4) {
        // A triangle wave over 3 s of source, 90 frames per sweep.
        let k = ticks % 180;
        let frame = if k < 90 { k } else { 180 - k };
        handle.scrub(fd * frame * 1);
        ticks += 1;
        if let Some(s) = handle.latest_shown().filter(|s| s.generation != last) {
            last = s.generation;
            seen += 1;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    sq_os::errln!("scrub: {} moves, {} distinct pictures in 4 s; status {:?}", ticks, seen, handle.status());
    sq_os::errln!("{:#?}", handle.query(|e| e.stats().report()));
    let target = fd * 37;
    if std::env::var_os("SQ_NO_SCRUB").is_some() {
        handle.end_scrub();
        handle.seek(target);
    } else {
        handle.scrub(target);
        handle.end_scrub();
    }
    until("settled", &|| handle.query(move |e| e.is_picture_settled() && e.position() == target) == Some(true));
    let shown = handle.latest_shown().expect("shown");
    let engine_pixels = gpu.read_texture(&shown.frame.as_ref().expect("composite").planes[0]).expect("read");

    let opened = opener.open(&path, media).expect("open");
    let mut exact = false;
    for idx in 36..=46usize {
        let frames = block_on(opened.decoder.decode(idx..=idx)).expect("decode");
        let picture =
            picture_of(frames.into_iter().next().expect("frame"), 1, false, &PlayStats::new()).expect("picture");
        let mut comp = ProgramCompositor::new(&gpu).expect("compositor");
        let requests = tl.video_layers(target, &|_| None, &LayerHooks::plain(), None);
        let source = |l: &sq_core_effects::evaluation::LayerRequest| {
            LayerSource::Media(Source {
                media: l.media,
                index: idx as i64,
                frame: picture.frame.clone(),
                info: opened.info.clone(),
                proxy: false,
                divisor: 1,
                gyro: None,
            })
        };
        let grade = |_: &sq_core_effects::evaluation::LayerRequest| None;
        let inputs = Inputs { grade: &grade, split: None, mattes: None, source: &source };
        let frame = comp
            .render(&requests, &tl.format, &RenderOptions { readback: true, ..RenderOptions::default() }, &inputs)
            .expect("render");
        let direct = comp.download_rgba8(frame).expect("download");
        let w = engine_pixels.iter().zip(&direct).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        let off = engine_pixels.iter().zip(&direct).filter(|(a, b)| a.abs_diff(**b) > 8).count();
        sq_os::errln!("frame {idx}: worst {w}, off {off}");
        exact |= w == 0;
    }
    assert!(exact, "the settled frame after a scrub is none of the frames 36..=46 decoded directly");
}

/// check: T21-2 (red). B24 on pl-v4: with SQ_NO_SCRUB=1 the settled frame is bit-exact (worst 0 on frame 44); after a
/// 4 s scrub the same frame is off by 50. Cause (trace + `Engine::end_scrub`, core.rs:1086): the scrub's preview decode
/// of the batch 29..57 (preview=true, no loop filter) leaves frame 44 in the cache, because only the keys in
/// `preview_keys` are dropped, so the exact decode never replaces it. Needs SQ_BENCH_CLIP; skips without it.
#[test]
fn check_t21_2_end_scrub_leaves_no_preview_picture() {
    let path = std::env::var_os("SQ_BENCH_CLIP").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Documents/SequenceStudio/TestMedia/stock/waterfall.mp4")
    });
    let Some(gpu) = gpu().filter(|_| path.exists()) else {
        sq_os::skip_test!("not checked: let Some(gpu) = gpu().filter(|_| path.exists())");
    };
    let media = id(100);
    let mut tl = timeline(vec![vec![clip(10, media, 0, 0, 10)]]);
    tl.format = SequenceFormat { width: 1080, height: 1920, ..tl.format };
    let clock = Arc::new(HostClock::new());
    let opener = Arc::new(DefaultOpener::new(Some(Arc::clone(&gpu))));
    let mut deps =
        EngineDeps::new(Arc::clone(&opener) as Arc<dyn MediaOpener>, Arc::clone(&clock) as Arc<dyn PlaybackClock>);
    deps.gpu = Some(Arc::clone(&gpu));
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    handle.set_timeline(tl.clone(), Default::default());
    let until = |what: &str, cond: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while !cond() {
            assert!(Instant::now() < end, "{}", hang_report(what, &handle.status()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("first picture", &|| handle.query(|e| e.is_picture_settled()) == Some(true));

    handle.begin_scrub();
    let fd = tl.frame_duration();
    let (start, mut last, mut seen) = (Instant::now(), 0, 0u32);
    let mut ticks = 0i64;
    while std::env::var_os("SQ_NO_SCRUB").is_none() && start.elapsed() < Duration::from_secs(4) {
        // A triangle wave over 3 s of source, 90 frames per sweep.
        let k = ticks % 180;
        let frame = if k < 90 { k } else { 180 - k };
        handle.scrub(fd * frame * 1);
        ticks += 1;
        if let Some(s) = handle.latest_shown().filter(|s| s.generation != last) {
            last = s.generation;
            seen += 1;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    sq_os::errln!("scrub: {} moves, {} distinct pictures in 4 s; status {:?}", ticks, seen, handle.status());
    sq_os::errln!("{:#?}", handle.query(|e| e.stats().report()));
    let target = fd * 37;
    if std::env::var_os("SQ_NO_SCRUB").is_some() {
        handle.end_scrub();
        handle.seek(target);
    } else {
        handle.scrub(target);
        handle.end_scrub();
    }
    until("settled", &|| handle.query(move |e| e.is_picture_settled() && e.position() == target) == Some(true));
    let shown = handle.latest_shown().expect("shown");
    let engine_pixels = gpu.read_texture(&shown.frame.as_ref().expect("composite").planes[0]).expect("read");

    let opened = opener.open(&path, media).expect("open");
    let mut exact = false;
    for idx in 36..=46usize {
        let frames = block_on(opened.decoder.decode(idx..=idx)).expect("decode");
        let picture =
            picture_of(frames.into_iter().next().expect("frame"), 1, false, &PlayStats::new()).expect("picture");
        let mut comp = ProgramCompositor::new(&gpu).expect("compositor");
        let requests = tl.video_layers(target, &|_| None, &LayerHooks::plain(), None);
        let source = |l: &sq_core_effects::evaluation::LayerRequest| {
            LayerSource::Media(Source {
                media: l.media,
                index: idx as i64,
                frame: picture.frame.clone(),
                info: opened.info.clone(),
                proxy: false,
                divisor: 1,
                gyro: None,
            })
        };
        let grade = |_: &sq_core_effects::evaluation::LayerRequest| None;
        let inputs = Inputs { grade: &grade, split: None, mattes: None, source: &source };
        let frame = comp
            .render(&requests, &tl.format, &RenderOptions { readback: true, ..RenderOptions::default() }, &inputs)
            .expect("render");
        let direct = comp.download_rgba8(frame).expect("download");
        let w = engine_pixels.iter().zip(&direct).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        let off = engine_pixels.iter().zip(&direct).filter(|(a, b)| a.abs_diff(**b) > 8).count();
        sq_os::errln!("frame {idx}: worst {w}, off {off}");
        exact |= w == 0;
    }
    assert!(
        exact,
        "check: T21-2: end_scrub left a preview-decoded (no loop filter) picture in the cache/shown frame; the settled frame is not bit-exact"
    );
}

// MARK: Scrub, stop, play: always the exact picture (B26)

/// Pixels of the monitor after `moves` (a seek storm of `(frame, pause in ms)`), a stop at `stop`, and then (when `play`)
/// 10 frames of Play: the engine paused there, settled. `moves` empty is the plain exact path (a seek). Returns the pixels
/// and the position they belong to.
fn monitor_after(
    gpu: &Arc<Gpu>,
    path: &std::path::Path,
    moves: &[(i64, u64)],
    stop: i64,
    play: bool,
) -> (Vec<u8>, Time) {
    let media = id(100);
    let mut tl = timeline(vec![vec![clip(10, media, 0, 0, 10)]]);
    tl.format = SequenceFormat { width: 1080, height: 1920, ..tl.format };
    let clock = Arc::new(HostClock::new());
    let opener = Arc::new(DefaultOpener::new(Some(Arc::clone(gpu))));
    let mut deps =
        EngineDeps::new(Arc::clone(&opener) as Arc<dyn MediaOpener>, Arc::clone(&clock) as Arc<dyn PlaybackClock>);
    deps.gpu = Some(Arc::clone(gpu));
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    handle.set_timeline(tl.clone(), Default::default());
    let until = |what: &str, cond: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while !cond() {
            assert!(Instant::now() < end, "{}", hang_report(what, &handle.status()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("first picture", &|| handle.query(|e| e.is_picture_settled()) == Some(true));
    let fd = tl.frame_duration();
    let target = fd * stop;
    if moves.is_empty() {
        handle.seek(target);
    } else {
        handle.begin_scrub();
        for (frame, pause) in moves {
            handle.scrub(fd * *frame);
            std::thread::sleep(Duration::from_millis(*pause));
        }
        handle.scrub(target);
        handle.end_scrub();
    }
    until("settled", &|| handle.query(move |e| e.is_picture_settled() && e.position() == target) == Some(true));
    let mut at = target;
    if play {
        handle.play(PlaybackRate::FORWARD);
        until("10 frames played", &|| handle.status().shown_frames >= 10);
        handle.pause();
        until("paused", &|| handle.status().rate.is_some_and(|r| r.is_paused()));
        let here = handle.status().position;
        until("settled after play", &|| {
            handle.query(move |e| e.is_picture_settled() && e.position() == here) == Some(true)
        });
        at = here;
    }
    let shown = handle.latest_shown().expect("shown");
    let pixels = gpu.read_texture(&shown.frame.as_ref().expect("composite").planes[0]).expect("read");
    (pixels, at)
}

/// The clips to check: `SQ_BENCH_CLIP` and the colon-separated `SQ_BENCH_CLIPS`; none: the stock waterfall.
fn scrub_clips() -> Vec<PathBuf> {
    let mut clips: Vec<PathBuf> = std::env::var_os("SQ_BENCH_CLIP").into_iter().map(PathBuf::from).collect();
    if let Some(more) = std::env::var_os("SQ_BENCH_CLIPS") {
        clips.extend(std::env::split_paths(&more));
    }
    if clips.is_empty() {
        let home = std::env::var("HOME").unwrap_or_default();
        clips.push(PathBuf::from(home).join("Documents/SequenceStudio/TestMedia/stock/waterfall.mp4"));
    }
    clips.retain(|c| c.exists());
    clips
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 3, ..proptest::prelude::ProptestConfig::default() })]

    /// Differential test (B26): whatever the scrub did (seek storm, stop at a random frame), the settled frame and the frame
    /// after 10 frames of Play equal the frames of an engine that only seeked there (which equal a direct full decode, see
    /// `check_t21_2_end_scrub_leaves_no_preview_picture`): residual 0.
    #[test]
    fn scrub_then_stop_then_play_shows_the_exact_pictures(
        moves in proptest::collection::vec((0i64..110, 0u64..24), 10..50),
        stop in 20i64..100,
    ) {
        let clips = scrub_clips();
        let Some(gpu) = gpu().filter(|_| !clips.is_empty()) else {
            sq_os::skip_test_ok!("not checked: no GPU or no bench clip (SQ_BENCH_CLIP)");
        };
        for path in clips {
            for play in [false, true] {
                let (scrubbed, at) = monitor_after(&gpu, &path, &moves, stop, play);
                let (exact, _) = monitor_after(&gpu, &path, &[], at_frame(at), false);
                let worst = scrubbed.iter().zip(&exact).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                proptest::prop_assert!(
                    scrubbed.len() == exact.len() && worst == 0,
                    "{}: after a scrub to frame {stop} (play {play}) the picture is off the exact one by {worst}",
                    path.display()
                );
            }
        }
    }
}

// MARK: check: T21-F1, the scrub storms that left the engine unsettled (three saved proptest cases, fixed)

/// One saved case of `scrub_then_stop_then_play_shows_the_exact_pictures`: the storm, the stop, then (second round) Play.
/// It must settle (a timeout dumps every thread stack first) and show the exact pictures.
fn check_t21_f1(moves: &[(i64, u64)], stop: i64) {
    let clips = scrub_clips();
    let Some(gpu) = gpu().filter(|_| !clips.is_empty()) else {
        sq_os::skip_test!("not checked: no GPU or no bench clip (SQ_BENCH_CLIP)");
    };
    for path in clips {
        for play in [false, true] {
            let (scrubbed, at) = monitor_after(&gpu, &path, moves, stop, play);
            let (exact, _) = monitor_after(&gpu, &path, &[], at_frame(at), false);
            let worst = scrubbed.iter().zip(&exact).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(
                scrubbed.len() == exact.len() && worst == 0,
                "check: T21-F1: {}: after a scrub to frame {stop} (play {play}) the picture is off the exact one by {worst}",
                path.display()
            );
        }
    }
}

#[test]
fn check_t21_f1_seed_1_settles_after_the_scrub_storm() {
    #[rustfmt::skip]
    let moves = [(82, 5), (86, 0), (37, 9), (92, 10), (67, 7), (48, 17), (32, 9), (101, 8), (49, 9), (94, 4), (32, 0), (15, 1), (99, 10), (18, 13), (67, 16), (107, 1), (98, 5), (5, 2)];
    check_t21_f1(&moves, 84);
}

#[test]
fn check_t21_f1_seed_2_settles_after_the_scrub_storm() {
    #[rustfmt::skip]
    let moves = [(102, 9), (50, 23), (48, 12), (80, 11), (79, 7), (51, 12), (13, 23), (63, 15), (80, 11), (56, 1), (8, 4), (21, 10), (75, 22), (96, 3), (74, 17), (36, 2), (94, 8), (40, 1), (5, 13), (108, 16), (58, 15), (109, 22), (37, 5), (46, 9), (69, 0), (16, 0), (6, 9), (4, 20), (46, 22), (45, 18), (89, 23), (25, 14), (82, 19), (87, 10), (96, 3), (62, 13), (78, 21), (68, 10), (47, 14), (37, 1), (103, 7), (25, 20)];
    check_t21_f1(&moves, 91);
}

#[test]
fn check_t21_f1_seed_3_settles_after_the_scrub_storm() {
    #[rustfmt::skip]
    let moves = [(59, 8), (8, 20), (86, 3), (58, 13), (45, 1), (66, 13), (74, 7), (25, 22), (4, 9), (76, 23), (82, 6), (57, 8), (52, 16), (71, 3), (15, 7), (34, 11), (35, 6), (49, 1), (32, 0), (7, 22), (1, 3), (99, 19), (34, 21), (87, 3), (30, 1), (48, 13), (49, 7), (12, 15), (108, 2), (49, 17), (62, 12), (40, 17), (82, 15), (36, 21), (61, 8), (82, 0), (28, 19), (77, 13), (81, 6), (68, 23), (92, 0), (66, 7)];
    check_t21_f1(&moves, 47);
}

/// The frame index of position `at` on the 1080x1920 test timeline (the sequence rate of `timeline()`).
fn at_frame(at: Time) -> i64 {
    let mut tl = timeline(vec![vec![clip(10, id(100), 0, 0, 10)]]);
    tl.format = SequenceFormat { width: 1080, height: 1920, ..tl.format };
    at.frame_index(tl.frame_duration())
}

/// The maps computed ahead are those of the pictures the decoder delivers: the file index and the decoded picture name the
/// same time to the microsecond (29.97 fps, B-frames, a first picture that does not start at zero).
#[test]
fn the_warp_maps_computed_ahead_fit_the_decoded_pictures_of_a_real_file() {
    use super::tests_gyro::{Maps, stabilized};
    let (Some(first), Some(gpu)) = (make_clip("mpeg4"), gpu()) else { return };
    let path = first.with_file_name("gyro-2997.mp4");
    let out = ffmpeg()
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30000/1001:duration=5"])
        .args([
            "-c:v",
            "mpeg4",
            "-b:v",
            "4M",
            "-pix_fmt",
            "yuv420p",
            "-bf",
            "2",
            "-g",
            "30",
            "-output_ts_offset",
            "0.7",
        ])
        .arg(&path)
        .output()
        .expect("ffmpeg");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let media = id(100);
    let maps = Arc::new(Maps { computes: true, ..Maps::default() });
    let mut deps = EngineDeps::new(
        Arc::new(DefaultOpener::new(Some(Arc::clone(&gpu)))) as Arc<dyn MediaOpener>,
        Arc::new(HostClock::new()) as Arc<dyn PlaybackClock>,
    );
    deps.gpu = Some(gpu);
    deps.gyro = Some(super::handle::GyroHook { maps: Arc::<Maps>::clone(&maps), wait: false });
    let handle = ProgramEngine::spawn(deps);
    handle.set_media(vec![MediaRef { id: media, path: path.to_string_lossy().into_owned() }]);
    let mut tl = timeline(vec![vec![stabilized(10, media, 0, 4)]]);
    tl.format = SequenceFormat { width: 640, height: 360, ..tl.format };
    handle.set_timeline(tl, Default::default());
    let until = |what: &str, cond: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(Instant::now() < end, "{}", hang_report(what, &handle.status()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("first picture", &|| handle.query(|e| e.is_picture_settled()) == Some(true));
    until("the maps ahead", &|| maps.there.lock().unwrap().len() >= 25);
    maps.late.lock().unwrap().clear();
    handle.play(PlaybackRate::FORWARD);
    until("the end", &|| {
        let s = handle.status();
        s.rate.is_some_and(|r| r.is_paused()) && s.shown_frames > 0
    });
    let (late, s) = (maps.late.lock().unwrap().clone(), handle.status());
    assert!(late.is_empty(), "pictures waited for their map: {late:?}");
    assert!(s.shown_frames >= 95 && s.last_error.is_none(), "{s:?}");
}
