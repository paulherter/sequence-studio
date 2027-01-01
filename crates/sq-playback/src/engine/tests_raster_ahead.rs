// SPDX-License-Identifier: GPL-3.0-or-later
//! Playing draws no text, shape, Lottie frame or caption on the render thread. The tests play the engine's part on their own
//! thread: announce the coming frames (`ahead_steps`, `prepare`), then ask for the pictures of the frame
//! (`layer_playing`, `caption_playing`), and count what was drawn on that thread. `layer`, the paused path, is the reference.

use super::caption_plan::CaptionLayerRequest;
use super::handle::RasterProvider;
use super::layer_rasters::{LayerRasters, drawn_on_this_thread};
use super::title_frames_check::animated_title;
use sq_core_edit::playback::PlaybackRate;
use sq_core_effects::effect_transform_stage::MotionBlurSamples;
use sq_core_effects::evaluation::LayerRequest;
use sq_core_graphics::lottie_generator::LottieSpec;
use sq_core_model::{ClipTransform, GeneratorRef, Project, SequenceFormat, ShapeKind, ShapeStyle};
use sq_core_time::{Id, SequentialIds, Time, Vec2};
use sq_lottie::lottie_document::LottieRenderer;
use sq_lottie::lottie_renderer::{LottieDrawing, LottieEngine};
use sq_render::program::Raster;

/// Every Lottie frame is another shade.
struct ShadeEngine;
struct ShadeDrawing;

impl LottieEngine for ShadeEngine {
    fn open(&self, _: &[u8]) -> Option<Box<dyn LottieDrawing>> {
        Some(Box::new(ShadeDrawing))
    }
}

impl LottieDrawing for ShadeDrawing {
    fn render(&mut self, frame: f32, width: usize, height: usize) -> Option<Vec<u8>> {
        Some([(frame * 4.0) as u8, 90, 30, 255].repeat(width * height))
    }
}

const FRAMES: i64 = 50;

fn canvas() -> SequenceFormat {
    SequenceFormat { width: 640, height: 360, ..SequenceFormat::new(Time::new(1, 25)) }
}

fn request(clip: u128, generator: GeneratorRef, frame: i64) -> LayerRequest {
    let mut r = LayerRequest::new(Id::from_u128(clip), Id::from_u128(clip), Id::from_u128(9), Time::new(frame, 25));
    r.generator = Some(generator);
    r.local_time = Time::new(frame, 25);
    r.clip_duration = Some(Time::new(FRAMES, 25));
    r.transform.position = Vec2::new(frame as f64 * 3.0, -20.0);
    r
}

fn title(frame: i64) -> LayerRequest {
    let mut r = request(1, animated_title("SMOOTH"), frame);
    let (t, step) = (r.local_time, Time::new(1, 100));
    r.motion_blur = Some(MotionBlurSamples {
        format: canvas(),
        transforms: vec![r.transform; 3],
        local_times: vec![t, t + step, t + step * 2],
    });
    r
}

/// A shape whose width follows keyframes: another picture on every frame.
fn shape(frame: i64) -> LayerRequest {
    let mut r = request(2, GeneratorRef::shape(ShapeKind::Rectangle), frame);
    let effect = Project::default_shape_effect(&mut SequentialIds::default(), ShapeKind::Rectangle, 640, 360);
    let mut style = ShapeStyle::evaluate(ShapeKind::Rectangle, Some(&effect), Time::ZERO).expect("style");
    style.width = 100.0 + frame as f64;
    r.shape = Some(style);
    r
}

fn lottie(frame: i64) -> LayerRequest {
    let json = r#"{"v":"5.7.0","fr":25,"ip":0,"op":60,"w":100,"h":100,"nm":"t","ddd":0,"assets":[],"layers":[]}"#;
    request(3, LottieSpec::new(json.as_bytes().to_vec(), "shade.json").generator(), frame)
}

fn layers(frame: i64) -> Vec<LayerRequest> {
    vec![title(frame), shape(frame), lottie(frame)]
}

/// A caption with another word every five frames.
fn caption(frame: i64) -> CaptionLayerRequest {
    CaptionLayerRequest {
        reference: animated_title(&format!("WORD {}", frame / 5)),
        position: Vec2::new(0.0, 100.0),
        local_time: Time::new(frame % 5, 25),
        duration: Time::new(5, 25),
        opacity: 0.8,
    }
}

fn rasters() -> LayerRasters {
    LayerRasters::with_lottie(LottieRenderer::new(Box::new(ShadeEngine)))
}

fn announce(r: &LayerRasters, frame: i64) {
    for step in r.ahead_steps(frame, PlaybackRate::FORWARD) {
        let f = frame + step;
        if (0..FRAMES).contains(&f) {
            r.prepare(layers(f), vec![caption(f)], &canvas(), f);
        }
    }
}

fn same_place(a: &Raster, b: &Raster) -> bool {
    (a.width, a.height, a.layer_width, a.layer_height) == (b.width, b.height, b.layer_width, b.layer_height)
        && a.transform == b.transform
        && a.corner_radius == b.corner_radius
}

/// The picture for playback is the exact one in half floats.
fn same_picture(playing: &Raster, exact: &Raster) -> bool {
    let half = playing.half.as_ref().expect("drawn ahead in half floats");
    half.len() == exact.pixels.len()
        && half.iter().zip(exact.pixels.iter()).all(|(h, e)| {
            let h = half::f16::from_bits(*h).to_f32();
            (h - e).abs() <= (e.abs() / 2048.0).max(1e-7)
        })
}

#[test]
fn playing_draws_nothing_on_the_render_thread() {
    let (played, reference) = (rasters(), rasters());
    // The paused engine announces the first second before Play.
    for _ in 0..4 {
        announce(&played, 0);
    }
    played.wait_until_drawn();
    for frame in 0..FRAMES {
        announce(&played, frame);
        let before = drawn_on_this_thread();
        let got: Vec<Raster> = layers(frame).iter().filter_map(|l| played.layer_playing(l, &canvas())).collect();
        let word = played.caption_playing(&caption(frame), &canvas()).expect("caption");
        assert_eq!(drawn_on_this_thread() - before, 0, "frame {frame}: drawn on the render thread");
        played.wait_until_drawn();
        // The reference is the path every frame took before; it draws here.
        let want: Vec<Raster> = layers(frame).iter().filter_map(|l| reference.layer(l, &canvas())).collect();
        assert_eq!((got.len(), want.len()), (3, 3));
        for (n, (a, b)) in got.iter().zip(&want).enumerate() {
            assert!(same_place(a, b) && same_picture(a, b), "frame {frame}, layer {n} differs");
        }
        let want = reference.caption(&caption(frame), &canvas()).expect("caption");
        assert!(same_place(&word, &want) && same_picture(&word, &want), "frame {frame}: caption differs");
    }
    assert_eq!((played.misses(), played.waits()), (0, 0));
    assert!(drawn_on_this_thread() > 60, "the reference drew on this thread: the counter counts");
}

/// A jump into the middle of an animated title while playing: every frame shows a picture at the right place, drawn
/// elsewhere, and once the workers have caught up there are no more misses.
#[test]
fn a_jump_never_leaves_a_hole_and_never_draws_on_the_render_thread() {
    let r = rasters();
    let before = drawn_on_this_thread();
    for frame in (0..4).chain(30..FRAMES) {
        announce(&r, frame);
        for l in layers(frame) {
            assert!(r.layer_playing(&l, &canvas()).is_some(), "frame {frame}: a hole");
        }
        assert!(r.caption_playing(&caption(frame), &canvas()).is_some(), "frame {frame}: no caption");
        if frame == 34 {
            r.wait_until_drawn();
        }
        if frame == 35 {
            let missed = r.misses();
            announce(&r, 36);
            r.wait_until_drawn();
            for l in layers(36) {
                r.layer_playing(&l, &canvas());
            }
            assert_eq!(r.misses(), missed, "missed after the workers caught up");
        }
    }
    assert_eq!(drawn_on_this_thread(), before);
}

/// The picture is late: the last one of the layer is shown, placed where the frame wants it.
#[test]
fn a_miss_shows_the_last_picture_at_the_new_place() {
    let r = rasters();
    announce(&r, 0);
    r.wait_until_drawn();
    let first = r.layer_playing(&title(0), &canvas()).expect("picture");
    r.shared_queue_blocked(|| {
        let next = r.layer_playing(&title(20), &canvas()).expect("never a hole");
        assert_eq!(next.key, first.key, "the last picture");
        assert_eq!(next.transform.position.x - first.transform.position.x, 60.0, "at the new place");
    });
    assert_eq!((r.misses(), r.waits()), (1, 0));
}

/// Pausing on a frame drawn for playback shows the exact picture, under another key, so its upload is not reused.
#[test]
fn a_paused_picture_after_playing_is_the_exact_one() {
    let r = rasters();
    announce(&r, 0);
    r.wait_until_drawn();
    for (played, l) in layers(4).iter().map(|l| (r.layer_playing(l, &canvas()).expect("picture"), l)) {
        let paused = r.layer(l, &canvas()).expect("picture");
        let fresh = rasters().layer(l, &canvas()).expect("picture");
        assert!(paused.half.is_none() && paused.key != played.key);
        assert!(paused.pixels.iter().zip(fresh.pixels.iter()).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(paused.pixels.len() == fresh.pixels.len() && same_place(&paused, &fresh));
    }
}

/// An open shutter on a resting title: only the placement changes between the samples, and playing gives the samples of the
/// paused picture without a drawing.
#[test]
fn an_open_shutter_places_one_picture_along_the_motion() {
    let r = rasters();
    let mut l = title(25);
    if let Some(mb) = l.motion_blur.as_mut() {
        for (n, t) in mb.transforms.iter_mut().enumerate() {
            *t = ClipTransform { position: Vec2::new(n as f64 * 7.0, 0.0), rotation: n as f64, ..*t };
        }
    }
    let exact = rasters().layer(&l, &canvas()).expect("picture");
    r.prepare(vec![l.clone()], Vec::new(), &canvas(), 25);
    r.wait_until_drawn();
    let before = drawn_on_this_thread();
    let playing = r.layer_playing(&l, &canvas()).expect("picture");
    assert_eq!(drawn_on_this_thread(), before);
    assert_eq!(playing.sample_transforms.len(), 3);
    assert_eq!(playing.sample_transforms, exact.sample_transforms);
}

/// The blinking typewriter cursor is another picture of the same resting letters: it needs a key of its own, or the
/// compositor shows the upload of the frame before.
#[test]
fn a_blinking_cursor_is_another_picture() {
    use sq_core_model::anchored_animation::{AnimationSet, KeyframeTemplate, TextAnimator, TextCursor};
    let mut animator: TextAnimator = serde_json::from_str(
        r#"{"effect":"typewriter","unit":"character","duration":{"value":1,"timescale":25},"stagger":{"value":1,"timescale":25}}"#,
    )
    .expect("animator");
    animator.cursor =
        Some(TextCursor { glyph: "|".into(), blink: Time::new(2, 25), color: None, hold_after: Time::new(40, 25) });
    let mut anim = KeyframeTemplate::none();
    anim.duration = Time::new(10, 25);
    anim.text_animator = Some(animator);
    let set = AnimationSet::single(Some(&anim));
    let _ = animated_title("fonts");
    let template = sq_text::text_template::TextTemplate::new("t", "ABC", Default::default());
    let g = sq_text::text_generator::TextGenerator::make_ref(&template, set.as_ref()).expect("ref");
    let r = rasters();
    let pictures: Vec<Raster> =
        (10..30).map(|f| r.layer(&request(5, g.clone(), f), &canvas()).expect("picture")).collect();
    let mut blinked = false;
    for w in pictures.windows(2) {
        blinked |= w[0].pixels != w[1].pixels;
        assert_eq!(w[0].key == w[1].key, w[0].pixels == w[1].pixels, "one key for two pictures");
    }
    assert!(blinked, "the cursor never blinked");
}

/// Counts what the engine's render thread draws while `playing` is set and forwards everything to the real provider.
struct RenderThreadDraws {
    inner: super::layer_rasters::LayerRasters,
    playing: std::sync::atomic::AtomicBool,
    drawn: std::sync::atomic::AtomicU64,
    asked: std::sync::atomic::AtomicU64,
}

impl RenderThreadDraws {
    fn count<T>(&self, f: impl FnOnce() -> T) -> T {
        use std::sync::atomic::Ordering::SeqCst;
        let before = super::layer_rasters::drawn_on_this_thread();
        let out = f();
        if self.playing.load(SeqCst) && std::thread::current().name() != Some("sq-raster-warm") {
            self.asked.fetch_add(1, SeqCst);
            self.drawn.fetch_add(super::layer_rasters::drawn_on_this_thread() - before, SeqCst);
        }
        out
    }
}

impl RasterProvider for RenderThreadDraws {
    fn layer(&self, r: &LayerRequest, c: &SequenceFormat) -> Option<Raster> {
        self.count(|| self.inner.layer(r, c))
    }
    fn caption(&self, l: &CaptionLayerRequest, c: &SequenceFormat) -> Option<Raster> {
        self.count(|| self.inner.caption(l, c))
    }
    fn layer_ahead(&self, r: &LayerRequest, c: &SequenceFormat, fd: Time) -> usize {
        self.inner.layer_ahead(r, c, fd)
    }
    fn is_offline(&self, r: &LayerRequest, c: &SequenceFormat) -> bool {
        self.inner.is_offline(r, c)
    }
    fn layer_playing(&self, r: &LayerRequest, c: &SequenceFormat) -> Option<Raster> {
        self.count(|| self.inner.layer_playing(r, c))
    }
    fn caption_playing(&self, l: &CaptionLayerRequest, c: &SequenceFormat) -> Option<Raster> {
        self.count(|| self.inner.caption_playing(l, c))
    }
    fn draws_window(&self) -> bool {
        self.inner.draws_window()
    }
    fn ahead_steps(&self, f: i64, r: PlaybackRate) -> std::ops::Range<i64> {
        self.inner.ahead_steps(f, r)
    }
    fn prepare(&self, l: Vec<LayerRequest>, t: Vec<CaptionLayerRequest>, c: &SequenceFormat, f: i64) {
        self.count(|| self.inner.prepare(l, t, c, f));
    }
    fn restart_ahead(&self) {
        self.inner.restart_ahead();
    }
}

/// The whole engine: animated titles, a keyframed shape, Lottie and captions, played from a warm start, across title starts
/// and after a jump. The render thread draws none of them.
#[test]
fn the_playing_engine_draws_no_text_shape_or_lottie_on_its_render_thread() {
    use super::testkit::{FakeOpener, clip, id, timeline};
    use std::sync::Arc;
    use std::sync::atomic::Ordering::SeqCst;
    use std::time::Duration;
    let Some(gpu) = sq_gpu::gpu::Gpu::new().ok() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let mut tracks = Vec::new();
    let titles = (0..3u128).map(|n| {
        let mut c = clip(10 + n, id(100 + n), 0, n as i64, 1);
        c.generator = Some(animated_title(&format!("TITLE {n}")));
        c
    });
    tracks.push(titles.collect::<Vec<_>>());
    let mut c = clip(20, id(200), 0, 0, 3);
    c.generator = Some(GeneratorRef::shape(ShapeKind::Rectangle));
    let mut e = Project::default_shape_effect(&mut SequentialIds::default(), ShapeKind::Rectangle, 640, 360);
    let mut keyed = 0;
    for p in e.parameters.values_mut() {
        if keyed == 0 && p.value > 50.0 {
            p.track = sq_core_time::KeyframeTrack::with_keys(vec![
                sq_core_time::Keyframe::new(id(301), Time::ZERO, 100.0),
                sq_core_time::Keyframe::new(id(302), Time::seconds(3), 300.0),
            ]);
            keyed += 1;
        }
    }
    assert_eq!(keyed, 1, "the shape is keyframed");
    c.effects.push(e);
    tracks.push(vec![c]);
    let mut c = clip(30, id(300), 0, 0, 3);
    c.generator = lottie(0).generator;
    tracks.push(vec![c]);
    let mut tl = timeline(tracks);
    tl.format = SequenceFormat { width: 640, height: 360, ..tl.format };
    let items: Vec<_> = (0..6)
        .map(|n| {
            serde_json::json!({"id": id(400 + n as u128), "lines": [format!("WORD {n}")], "styleRef": "", "animationRef": "",
                "range": {"start": {"value": n, "timescale": 2}, "duration": {"value": 1, "timescale": 2}}})
        })
        .collect();
    let track = serde_json::from_value(serde_json::json!({"id": id(8), "items": items})).expect("caption track");
    tl.caption_tracks = vec![track];
    let rasters = Arc::new(RenderThreadDraws {
        inner: self::rasters(),
        playing: Default::default(),
        drawn: Default::default(),
        asked: Default::default(),
    });
    let clock = Arc::new(sq_audio_out::clock::HostClock::new());
    let mut deps = super::handle::EngineDeps::new(Arc::new(FakeOpener::default()), clock);
    deps.gpu = Some(gpu);
    deps.rasters = Some(Arc::clone(&rasters) as Arc<dyn RasterProvider>);
    deps.planner = Some(Arc::new(super::caption_preview::CaptionPreview));
    let engine = super::core::ProgramEngine::spawn(deps);
    engine.set_timeline(tl, Default::default());
    engine.seek(Time::ZERO);
    std::thread::sleep(Duration::from_millis(1500));
    let (m0, w0) = (rasters.inner.misses(), rasters.inner.waits());
    rasters.playing.store(true, SeqCst);
    engine.play(PlaybackRate::FORWARD);
    std::thread::sleep(Duration::from_millis(2300));
    let straight = (rasters.drawn.load(SeqCst), rasters.inner.misses() - m0, rasters.inner.waits() - w0);
    engine.seek(Time::new(11, 10));
    std::thread::sleep(Duration::from_millis(900));
    let drawn = rasters.drawn.load(SeqCst);
    rasters.playing.store(false, SeqCst);
    let (misses, waits) = (rasters.inner.misses() - m0, rasters.inner.waits() - w0);
    engine.pause();
    sq_os::errln!(
        "asked {}, straight play drawn/misses/waits {straight:?}, with a jump {drawn}/{misses}/{waits}",
        rasters.asked.load(SeqCst)
    );
    assert!(rasters.asked.load(SeqCst) > 100, "it did not play");
    assert_eq!(drawn, 0, "pictures drawn on the render thread while playing");
    assert_eq!((straight.1, straight.2), (0, 0), "misses and waits from a warm start across the title starts");
}
