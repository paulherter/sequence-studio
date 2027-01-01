// SPDX-License-Identifier: GPL-3.0-or-later
// Swift: WinTimelineFrameSource / WinCompositor (title, shape, Lottie and caption layers)
//! The drawn layers of the Program frame: titles and captions are drawn by `sq-text`, shapes by `PortableShapeRenderer` and
//! Lottie clips by a `sq-lottie` renderer, all on the CPU into premultiplied linear [`Raster`]s the compositor uploads once
//! per picture.
//! An unreadable Lottie file or Date Stamp shows the offline slate (`RasterProvider::is_offline`), as in Swift.

use super::caption_plan::CaptionLayerRequest;
use super::handle::RasterProvider;
use super::raster_ahead::{Ask, Job, Pixels, Queue, Shown, Store, half_pixels};
use sq_core_edit::playback::PlaybackRate;
use sq_core_effects::evaluation::LayerRequest;
use sq_core_graphics::date_stamp::DATE_STAMP_KIND;
use sq_core_graphics::lottie_generator::LOTTIE_KIND;
use sq_core_graphics::text_animator_model::{TextCharacterState, TextUnits};
use sq_core_model::anchored_animation::{AnimationSample, AnimationSet};
use sq_core_model::{ClipTransform, GeneratorRef, SequenceFormat, ShapeStyle};
use sq_core_time::{Id, Time};
use sq_lottie::lottie_document::{LottieRenderer, PortableFrame as LottieFrame};
use sq_render::compositor::FootageFill;
use sq_render::program::Raster;
use sq_text::date_stamp_text::DateStampText;
use sq_text::portable_shape_renderer::PortableShapeRenderer;
use sq_text::text_generator::TextGenerator;
use sq_text::text_generator_portable::{PortableTextFrame, TextPictureState};
use sq_text::text_style::TextFootageFill;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Not;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Most pictures kept between frames.
const KEPT: usize = 64;
/// Most pixel bytes the kept text pictures hold (a caption picture is a few MB).
const KEPT_BYTES: usize = 256 << 20;

/// Most pixel bytes the kept animation pictures of titles hold (`AnimatedPictures`): every distinct frame of a title's In
/// and Out animation is one picture (a 240 pt title with a wide shadow is 10-20 MB per frame, 0.4 s In + stagger = 18 frames).
pub const ANIMATED_BYTES: usize = 384 << 20;
/// Most frames one draw-ahead run looks at (60 s at 30 fps); a longer clip's Out animation is drawn when it plays.
const AHEAD_FRAMES: i64 = 1800;
/// Frames after which a clip that is not on screen gives up its last picture.
const LAST_FRAMES: i64 = 30;
/// Threads of one draw-ahead run: the composite and the decoders keep the other cores.
const AHEAD_THREADS: usize = 2;

#[derive(Default)]
struct Kept {
    /// Every distinct picture of the titles with a text animator (each animation frame and the resting picture), of shapes,
    /// and what the window ahead of the playhead draws.
    animated: Store,
    /// The last frame of each ref: an animated title that has not changed its glyph states keeps its picture.
    frames: HashMap<u64, (PortableTextFrame, Arc<Vec<f32>>)>,
    /// The last style of each shape clip with its picture key: the key is built from the style's text, once per change.
    shape_keys: HashMap<Id, (ShapeStyle, u64)>,
    /// The layout units of animated texts by ref: sampling a frame then needs no text layout.
    units: HashMap<u64, TextUnits>,
    /// What each clip showed last while playing: a miss shows it again.
    last: HashMap<Id, (Shown, Pixels, u64, i64)>,
    /// Lottie clips whose document a worker has opened (clip, payload length), and whether it is readable.
    lottie_open: HashMap<(Id, usize), bool>,
    /// When each slot of `frames` was last stored: the oldest goes first when the count or the bytes are over the limit.
    used: HashMap<u64, u64>,
    clock: u64,
}

impl Kept {
    /// Keeps `frame` for `slot` and drops the least recently stored slots past `KEPT` / `KEPT_BYTES`. Clearing everything at
    /// the limit threw away the pictures the prefetch had drawn for titles seconds ahead (every caption cue is a slot of its
    /// own: 5 per second): the title's first frame was drawn again inside the composite (11-20 ms, a 50 ms gap).
    fn store(&mut self, slot: u64, frame: PortableTextFrame, pixels: Arc<Vec<f32>>) {
        self.clock += 1;
        self.used.insert(slot, self.clock);
        self.frames.insert(slot, (frame, pixels));
        let mut bytes: usize = self.frames.values().map(|(_, p)| p.len() * 4).sum();
        while self.frames.len() > KEPT || bytes > KEPT_BYTES {
            let Some(oldest) = self.used.iter().filter(|(k, _)| **k != slot).min_by_key(|(_, t)| **t).map(|(k, _)| *k)
            else {
                break;
            };
            self.used.remove(&oldest);
            if let Some((_, p)) = self.frames.remove(&oldest) {
                bytes -= p.len() * 4;
            }
        }
    }
}

thread_local! {
    static DRAWN_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Pictures (texts, shapes, Lottie frames, captions) the calling thread drew: on the render thread it stays still while playing.
pub fn drawn_on_this_thread() -> u64 {
    DRAWN_HERE.with(std::cell::Cell::get)
}

fn count_draw() {
    DRAWN_HERE.with(|c| c.set(c.get() + 1));
}

/// Draws the title, shape, Lottie and caption layers.
#[derive(Default)]
pub struct LayerRasters {
    shared: Arc<Shared>,
}

impl std::ops::Deref for LayerRasters {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.shared
    }
}

impl Drop for LayerRasters {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).stop = true;
        self.shared.work.notify_all();
    }
}

/// The pictures and the queue, shared with the worker threads.
#[derive(Default)]
pub struct Shared {
    kept: Mutex<Kept>,
    /// One lock per text reference: the same title is drawn by one thread at a time (a warm-up thread and the composite, or a
    /// duplicated lower third), so `previous` below is still the entry it was read from when the draw is stored.
    slots: Mutex<HashMap<u64, Arc<Mutex<()>>>>,
    /// Titles a draw-ahead run is working on: a second run for the same title returns at once.
    ahead_running: Mutex<std::collections::HashSet<u64>>,
    /// Text pictures drawn so far (still and animated, any thread): tests and the play trace read it.
    text_draws: std::sync::atomic::AtomicU64,
    lottie: Option<LottieRenderer>,
    queue: Mutex<Queue>,
    /// Wakes the workers: a job came, the playhead moved, or the end.
    work: Condvar,
    /// Wakes a render thread waiting for the first picture of a layer: a worker finished a job.
    done: Condvar,
    misses: std::sync::atomic::AtomicU64,
    waits: std::sync::atomic::AtomicU64,
    /// The workers take no job (tests).
    #[cfg(test)]
    held: std::sync::atomic::AtomicBool,
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Feeds the glyph states into `h` without formatting them. Same identity as hashing their `Debug` text: every field
/// by its bits (so 0.0 and -0.0 differ, as in the text), `None` apart from an empty list.
fn hash_states(states: Option<&[TextCharacterState]>, h: &mut impl Hasher) {
    let Some(states) = states else { return 0u8.hash(h) };
    1u8.hash(h);
    states.len().hash(h);
    for s in states {
        for u in [&s.in_state, &s.out_state] {
            for v in [u.opacity, u.scale, u.offset_x, u.offset_y, u.blur] {
                v.to_bits().hash(h);
            }
        }
        s.in_unit.hash(h);
        s.out_unit.hash(h);
    }
}

/// The identity of an animated title picture: the ref (`slot`), the canvas it is placed on and the states it is drawn with.
fn animated_key(slot: u64, canvas: &SequenceFormat, state: &TextPictureState) -> u64 {
    let mut k = DefaultHasher::new();
    slot.hash(&mut k);
    canvas.display_width().hash(&mut k);
    canvas.height.hash(&mut k);
    hash_states(state.character_states.as_deref(), &mut k);
    state.cursor.hash(&mut k);
    state.tracking.to_bits().hash(&mut k);
    k.finish()
}

impl LayerRasters {
    pub fn new() -> LayerRasters {
        LayerRasters::default()
    }

    /// Also draws Lottie clips through `renderer`; without one they stay invisible.
    pub fn with_lottie(renderer: LottieRenderer) -> LayerRasters {
        LayerRasters { shared: Arc::new(Shared { lottie: Some(renderer), ..Shared::default() }) }
    }

    /// Starts the worker threads once; false when the system gives none.
    fn ensure_workers(&self, queue: &mut Queue) -> bool {
        if queue.workers == 0 {
            let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
            for _ in 0..(cores / 4).clamp(AHEAD_THREADS, 4) {
                let shared = Arc::clone(&self.shared);
                let spawned = std::thread::Builder::new().name("sq-raster-ahead".into()).spawn(move || shared.run());
                queue.workers += usize::from(spawned.is_ok());
            }
        }
        queue.workers > 0
    }

    fn push(&self, job: Job) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.ensure_workers(&mut queue) {
            return false;
        }
        queue.push(job);
        drop(queue);
        self.work.notify_one();
        true
    }
}

impl Shared {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text `reference` at `local_time` placed by `base`; `None` for empty text.
    fn text(
        &self,
        reference: &GeneratorRef,
        local_time: Time,
        duration: Time,
        canvas: &SequenceFormat,
        base: &ClipTransform,
        pivot_at_text: bool,
    ) -> Option<(Raster, PortableTextFrame)> {
        let slot = hash_of(reference);
        let slot_lock = Arc::clone(self.slots.lock().unwrap_or_else(PoisonError::into_inner).entry(slot).or_default());
        let _drawing = slot_lock.lock().unwrap_or_else(PoisonError::into_inner);
        // The lock is not held while drawing (16-22 ms for a title): a warm-up thread drawing the next title must not stall
        // the composite that reads another kept picture.
        let mut previous = self.kept().frames.get(&slot).map(|(f, _)| f.clone());
        if previous.is_none() {
            // The window may have drawn it with exact pixels under its picture key only.
            let state = TextGenerator::picture_state(reference, local_time, duration, &mut None).ok()?;
            let mut kept = self.kept();
            if let Some((Shown::Text(frame), pixels)) = kept.animated.exact(animated_key(slot, canvas, &state)) {
                kept.store(slot, frame.clone(), pixels);
                previous = Some(frame);
            }
        }
        // An animation frame drawn before (an earlier pass, or the draw-ahead) is found by its glyph states.
        let found: std::cell::RefCell<Option<Arc<Vec<f32>>>> = std::cell::RefCell::new(None);
        // Titles only: a caption cue is a ref of its own (5 per second), its pictures would push the titles' out.
        let animated = |state: &TextPictureState| {
            if pivot_at_text {
                return None;
            }
            let key = animated_key(slot, canvas, state);
            let hit = self.kept.lock().unwrap_or_else(PoisonError::into_inner).animated.exact(key);
            if hit.is_none() && super::core::play_trace() {
                let k = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
                sq_os::errln!(
                    "[play-trace] {:.3}s animated MISS slot {slot:x} key {key:x}, cache {} pictures {} MB",
                    super::core::trace_clock(),
                    k.animated.pictures.len(),
                    k.animated.bytes >> 20
                );
            }
            let Some((Shown::Text(frame), pixels)) = hit else { return None };
            *found.borrow_mut() = Some(pixels);
            Some(frame)
        };
        let mut frame = TextGenerator::portable_frame_kept(
            reference,
            local_time,
            duration,
            canvas,
            1.0,
            previous.as_ref(),
            &animated,
        )
        .ok()??;
        let found = found.into_inner().filter(|_| frame.picture.pixels.is_empty());
        if !frame.picture.pixels.is_empty() {
            self.text_draws.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            count_draw();
        }
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        // A frame that shares the previous picture has no pixels of its own; if another slot's insert cleared `kept.frames`
        // (KEPT) in the gap, that picture is gone: draw again without `previous`.
        if found.is_none() && previous.is_some() && !kept.frames.contains_key(&slot) && frame.picture.pixels.is_empty()
        {
            drop(kept);
            frame = TextGenerator::portable_frame(reference, local_time, duration, canvas, 1.0, None).ok()??;
            self.text_draws.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            count_draw();
            kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        }
        let drawn_now = !frame.picture.pixels.is_empty();
        let pixels = match kept.frames.get(&slot).filter(|(old, _)| old.shares_picture(&frame)) {
            _ if found.is_some() => found.unwrap_or_default(),
            Some((_, pixels)) => Arc::clone(pixels),
            // The pixels move out of a freshly drawn picture (no copy of the whole raster); a picture another owner still
            // holds is copied by `make_mut` as before. The frame keeps only the size: everything after this reads the
            // pixels from `kept.frames` / the `Raster` (`shares_picture` compares sizes and states).
            None => Arc::new(std::mem::take(&mut Arc::make_mut(&mut frame.picture).pixels)),
        };
        let raster = text_raster(&frame, &Pixels::exact(Arc::clone(&pixels)), slot, base, canvas, pivot_at_text)?;
        if drawn_now && !pivot_at_text && frame.has_text_animator() {
            let state = TextPictureState {
                character_states: frame.character_states.clone(),
                cursor: frame.cursor,
                tracking: frame.tracking,
            };
            let key = animated_key(slot, canvas, &state);
            kept.animated.insert(key, Shown::Text(frame.clone()), Pixels::exact(Arc::clone(&pixels)), None);
        }
        kept.store(slot, frame.clone(), pixels);
        Some((raster, frame))
    }

    /// The motion-blur sample transforms of a text layer: the request's sample k (Motion at its time) placed by the text
    /// animation (Scale, Offset, Rotation, Opacity) evaluated at the same sub-frame time, so a title's In/Out motion blurs
    /// like the clip's own. Empty when the request has no samples.
    /// shortcut: a sample whose per-character states differ from the frame's is drawn again (only its placement is used);
    /// upgrade by sampling the animation without drawing.
    fn text_samples(
        reference: &GeneratorRef,
        request: &LayerRequest,
        duration: Time,
        canvas: &SequenceFormat,
        frame: &PortableTextFrame,
    ) -> Vec<ClipTransform> {
        let Some(mb) = request.motion_blur.as_ref().filter(|m| m.local_times.len() == m.transforms.len()) else {
            return Vec::new();
        };
        mb.transforms
            .iter()
            .zip(&mb.local_times)
            .map(|(base, local)| {
                match TextGenerator::portable_frame(reference, *local, duration, canvas, 1.0, Some(frame)) {
                    Ok(Some(f)) => f.layer_transform(base, canvas, false),
                    _ => frame.layer_transform(base, canvas, false),
                }
            })
            .collect()
    }

    /// Draws the animation frames of the title `request` that are not kept yet, from the request's frame to the end of
    /// its clip one `frame_duration` apart, into `AnimatedPictures`. Runs on the caller's thread (plus helpers), meant
    /// for a look-ahead thread: it never takes the title's slot lock, so the composite of a kept frame does not wait for
    /// it. Stops when the pictures of this run fill half the byte limit (they would push each other out).
    /// Returns the number of pictures drawn.
    pub fn draw_title_ahead(&self, request: &LayerRequest, canvas: &SequenceFormat, frame_duration: Time) -> usize {
        let Some(reference) = request.generator.as_ref().and_then(|g| match g.kind.as_str() {
            TextGenerator::KIND => Some(g.clone()),
            DATE_STAMP_KIND => DateStampText::text_ref(g),
            _ => None,
        }) else {
            return 0;
        };
        let duration = request.clip_duration.unwrap_or(Time::ZERO);
        let slot = hash_of(&reference);
        if !self.ahead_running.lock().unwrap_or_else(PoisonError::into_inner).insert(slot) {
            return 0;
        }
        // Which frames differ: sampled without drawing (the layout is done once).
        let mut units = None;
        let mut todo: Vec<(Time, u64)> = Vec::new();
        let mut found: Vec<u64> = Vec::new();
        for n in 0..AHEAD_FRAMES {
            let t = request.local_time + frame_duration * n;
            if t >= duration {
                break;
            }
            let Ok(state) = TextGenerator::picture_state(&reference, t, duration, &mut units) else { break };
            // No text animator: one resting picture, the title's first-picture warm-up draws it.
            if units.is_none() {
                break;
            }
            let key = animated_key(slot, canvas, &state);
            if todo.iter().any(|(_, k)| *k == key) {
                continue;
            }
            // A picture already kept counts as used now: second play, the pictures drawn in the first one are the oldest by
            // LRU, in timeline order, so the next title's draws would push out exactly the pictures this look-ahead found
            // (MAC-WARM: planned "1 to draw", 1.5 s later the composite drew 18 frames of 50-70 ms).
            if self.kept.lock().unwrap_or_else(PoisonError::into_inner).animated.exact(key).is_some() {
                found.push(key);
            } else {
                todo.push((t, key));
            }
        }
        // Far to near: the nearest picture gets the newest stamp, so a window larger than the cache loses its far end first.
        {
            let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            for key in found.iter().rev() {
                kept.animated.touch(*key);
            }
        }
        if super::core::play_trace() {
            let k = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            sq_os::errln!(
                "[play-trace] {:.3}s ahead plan slot {slot:x}: {} to draw, cache {} pictures {} MB",
                super::core::trace_clock(),
                todo.len(),
                k.animated.pictures.len(),
                k.animated.bytes >> 20
            );
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let bytes = std::sync::atomic::AtomicUsize::new(0);
        let drawn = std::sync::atomic::AtomicUsize::new(0);
        let limit = self.kept.lock().unwrap_or_else(PoisonError::into_inner).animated.limit / 2;
        let work = || {
            use std::sync::atomic::Ordering::Relaxed;
            while let Some((t, key)) = todo.get(next.fetch_add(1, Relaxed)) {
                if bytes.load(Relaxed) >= limit {
                    break;
                }
                let Ok(Some(mut frame)) = TextGenerator::portable_frame(&reference, *t, duration, canvas, 1.0, None)
                else {
                    continue;
                };
                self.text_draws.fetch_add(1, Relaxed);
                count_draw();
                let pixels = Arc::new(std::mem::take(&mut Arc::make_mut(&mut frame.picture).pixels));
                bytes.fetch_add(pixels.len() * 4, Relaxed);
                drawn.fetch_add(1, Relaxed);
                self.kept().animated.insert(*key, Shown::Text(frame), Pixels::exact(pixels), None);
            }
        };
        std::thread::scope(|s| {
            for _ in 1..AHEAD_THREADS.min(todo.len()) {
                s.spawn(work);
            }
            work();
        });
        self.ahead_running.lock().unwrap_or_else(PoisonError::into_inner).remove(&slot);
        drawn.into_inner()
    }

    /// Text pictures drawn since this was made (still and animated).
    pub fn text_draws(&self) -> u64 {
        self.text_draws.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn layer_drawn(&self, request: &LayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        let reference = request.generator.as_ref()?;
        match reference.kind.as_str() {
            TextGenerator::KIND => {
                let duration = request.clip_duration.unwrap_or(Time::ZERO);
                let (mut raster, frame) =
                    self.text(reference, request.local_time, duration, canvas, &request.transform, false)?;
                raster.corner_radius = request.corner_radius;
                raster.sample_transforms = Self::text_samples(reference, request, duration, canvas, &frame);
                Some(raster)
            }
            GeneratorRef::SHAPE => self.shape(request),
            LOTTIE_KIND => self.lottie(request, canvas),
            DATE_STAMP_KIND => {
                // Date Stamp: the same text layer as a title, built from its spec.
                let text = DateStampText::text_ref(reference)?;
                let duration = request.clip_duration.unwrap_or(Time::ZERO);
                let (mut raster, frame) =
                    self.text(&text, request.local_time, duration, canvas, &request.transform, false)?;
                raster.corner_radius = request.corner_radius;
                raster.sample_transforms = Self::text_samples(&text, request, duration, canvas, &frame);
                Some(raster)
            }
            _ => None,
        }
    }

    fn shape(&self, request: &LayerRequest) -> Option<Raster> {
        let style = request.shape.as_ref()?;
        let key = self.shape_key(request.clip, style);
        if let Some((shown, pixels)) = self.kept().animated.exact(key) {
            return flat_raster(&shown, &Pixels::exact(pixels), key, request);
        }
        // Drawn without the lock: a shape on a worker must not stall the composite that reads another picture.
        let (shown, pixels) = draw_shape(style);
        let pixels = Pixels::exact(pixels);
        self.kept().animated.insert(key, shown.clone(), pixels.clone(), None);
        flat_raster(&shown, &pixels, key, request)
    }

    fn shape_key(&self, clip: Id, style: &ShapeStyle) -> u64 {
        let mut kept = self.kept();
        if let Some((_, key)) = kept.shape_keys.get(&clip).filter(|(s, _)| s == style) {
            return *key;
        }
        let key = hash_of(&format!("{style:?}"));
        if kept.shape_keys.len() >= KEPT * 4 {
            kept.shape_keys.clear();
        }
        kept.shape_keys.insert(clip, (style.clone(), key));
        key
    }

    fn lottie(&self, request: &LayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        count_draw();
        let LottieFrame::Picture { key, width, height, pixels } = self.lottie.as_ref()?.portable_frame(request, canvas)
        else {
            return None;
        };
        Some(Raster {
            key: hash_of(&key),
            width: u32::try_from(width).ok()?,
            height: u32::try_from(height).ok()?,
            pixels: Arc::new(pixels),
            layer_width: width as f64,
            layer_height: height as f64,
            transform: request.transform,
            corner_radius: request.corner_radius,
            footage_fill: None,
            sample_transforms: Vec::new(),
            half: None,
        })
    }
}

/// The picture of a text frame placed by `base`.
fn text_raster(
    frame: &PortableTextFrame,
    pixels: &Pixels,
    slot: u64,
    base: &ClipTransform,
    canvas: &SequenceFormat,
    pivot_at_text: bool,
) -> Option<Raster> {
    // The picture's identity: the ref plus the glyph states it was drawn with (and the typewriter cursor when it shows: with
    // resting letters the blink is the only difference between two pictures).
    let mut k = DefaultHasher::new();
    slot.hash(&mut k);
    hash_states(frame.character_states.as_deref(), &mut k);
    frame.tracking.to_bits().hash(&mut k);
    if let Some(cursor) = frame.cursor {
        cursor.hash(&mut k);
    }
    pixels.half.is_some().then_some(HALF_KEY).hash(&mut k);
    Some(Raster {
        key: k.finish(),
        width: u32::try_from(frame.picture.width).ok()?,
        height: u32::try_from(frame.picture.height).ok()?,
        pixels: Arc::clone(&pixels.exact),
        half: pixels.half.clone(),
        layer_width: frame.width,
        layer_height: frame.height,
        transform: frame.layer_transform(base, canvas, pivot_at_text),
        corner_radius: 0.0,
        footage_fill: frame.footage_fill.map(|f| match f {
            TextFootageFill::Stencil => FootageFill::Stencil,
            TextFootageFill::Inverted => FootageFill::Inverted,
        }),
        sample_transforms: Vec::new(),
    })
}

/// Tells the uploaded half-float picture from the exact one of the same frame: a paused picture never shows the former.
const HALF_KEY: &str = "half";

/// A shape or Lottie picture placed by its request.
fn flat_raster(shown: &Shown, pixels: &Pixels, key: u64, request: &LayerRequest) -> Option<Raster> {
    let Shown::Flat { width, height, layer_width, layer_height } = *shown else { return None };
    Some(Raster {
        key: if pixels.half.is_some() { hash_of(&(key, HALF_KEY)) } else { key },
        width,
        height,
        pixels: Arc::clone(&pixels.exact),
        half: pixels.half.clone(),
        layer_width,
        layer_height,
        transform: request.transform,
        corner_radius: request.corner_radius,
        footage_fill: None,
        sample_transforms: Vec::new(),
    })
}

fn draw_shape(style: &ShapeStyle) -> (Shown, Arc<Vec<f32>>) {
    count_draw();
    let drawn = PortableShapeRenderer::render(style).and_then(|s| {
        let (width, height) = (u32::try_from(s.picture.width).ok()?, u32::try_from(s.picture.height).ok()?);
        Some((Shown::Flat { width, height, layer_width: s.width, layer_height: s.height }, Arc::new(s.picture.pixels)))
    });
    drawn.unwrap_or_else(|| (Shown::Nothing, Arc::default()))
}

/// A drawn text layer: the title of a request, or a Date Stamp's text.
fn text_of(request: &LayerRequest) -> Option<Cow<'_, GeneratorRef>> {
    let g = request.generator.as_ref()?;
    match g.kind.as_str() {
        TextGenerator::KIND => Some(Cow::Borrowed(g)),
        DATE_STAMP_KIND => DateStampText::text_ref(g).map(Cow::Owned),
        _ => None,
    }
}

/// `frame` with the text animation (Scale, Offset, Rotation, Opacity) of another time: a placement, never a drawing.
fn placed_at(
    frame: &PortableTextFrame,
    reference: &GeneratorRef,
    local_time: Time,
    duration: Time,
) -> PortableTextFrame {
    let mut f = frame.clone();
    let Ok((template, set)) = TextGenerator::decode(reference) else { return f };
    let anims = set.or_else(|| AnimationSet::single(template.animation.as_ref()));
    let a = anims.as_ref().map_or(AnimationSample::REST, |s| s.sample(local_time, duration));
    (f.opacity, f.scale, f.rotation) = (a.opacity, a.scale, a.rotation);
    (f.offset_x, f.offset_y) = (a.offset.x, a.offset.y);
    f
}

/// What the playing composite finds for a layer (lives for one lookup, so its size does not matter).
#[allow(clippy::large_enum_variant)]
enum Look {
    Hit(Shown, Pixels, u64),
    /// The layer has no picture at all (no text, an unreadable file).
    Hidden,
    Miss,
}

/// Playback: the render thread reads finished pictures only, the workers draw them.
impl Shared {
    /// The key of a text's picture at `local_time`. The layout runs once per ref.
    fn text_key(
        &self,
        reference: &GeneratorRef,
        local: Time,
        duration: Time,
        canvas: &SequenceFormat,
    ) -> Option<(u64, u64)> {
        let slot = hash_of(reference);
        let mut units = self.kept().units.get(&slot).cloned();
        let known = units.is_some();
        let state = TextGenerator::picture_state(reference, local, duration, &mut units).ok()?;
        if let Some(units) = units.filter(|_| !known) {
            let mut kept = self.kept();
            if kept.units.len() >= KEPT * 4 {
                kept.units.clear();
            }
            kept.units.insert(slot, units);
        }
        Some((slot, animated_key(slot, canvas, &state)))
    }

    fn look_text(&self, reference: &GeneratorRef, local: Time, duration: Time, canvas: &SequenceFormat) -> Look {
        let Some((slot, key)) = self.text_key(reference, local, duration, canvas) else { return Look::Hidden };
        let mut kept = self.kept();
        if let Some((shown, pixels)) = kept.animated.playing(key) {
            return Look::Hit(shown, pixels, slot);
        }
        // The resting picture a paused composite drew.
        let state = |f: &PortableTextFrame| TextPictureState {
            character_states: f.character_states.clone(),
            cursor: f.cursor,
            tracking: f.tracking,
        };
        match kept.frames.get(&slot).filter(|(f, _)| animated_key(slot, canvas, &state(f)) == key) {
            Some((f, pixels)) => Look::Hit(Shown::Text(f.clone()), Pixels::exact(Arc::clone(pixels)), slot),
            None => Look::Miss,
        }
    }

    fn look(&self, request: &LayerRequest, canvas: &SequenceFormat) -> Look {
        let Some(g) = request.generator.as_ref() else { return Look::Hidden };
        let key = match g.kind.as_str() {
            GeneratorRef::SHAPE => match request.shape.as_ref() {
                Some(style) => self.shape_key(request.clip, style),
                None => return Look::Hidden,
            },
            LOTTIE_KIND => {
                // Opening the file is the workers' business too.
                match self.kept().lottie_open.get(&(request.clip, g.payload.len())) {
                    None if self.lottie.is_some() => return Look::Miss,
                    Some(true) => {}
                    _ => return Look::Hidden,
                }
                match self.lottie.as_ref().and_then(|l| l.frame_key(request, canvas)) {
                    Some(k) => hash_of(&k),
                    None => return Look::Hidden,
                }
            }
            _ => {
                let Some(text) = text_of(request) else { return Look::Hidden };
                return self.look_text(&text, request.local_time, request.clip_duration.unwrap_or(Time::ZERO), canvas);
            }
        };
        match self.kept().animated.playing(key) {
            Some((shown, pixels)) => Look::Hit(shown, pixels, key),
            None => Look::Miss,
        }
    }

    /// `shown` as `request` places it now.
    fn place(
        shown: &Shown,
        pixels: &Pixels,
        id: u64,
        request: &LayerRequest,
        canvas: &SequenceFormat,
    ) -> Option<Raster> {
        let Shown::Text(frame) = shown else { return flat_raster(shown, pixels, id, request) };
        let text = text_of(request)?;
        let duration = request.clip_duration.unwrap_or(Time::ZERO);
        let now = placed_at(frame, &text, request.local_time, duration);
        let mut raster = text_raster(&now, pixels, id, &request.transform, canvas, false)?;
        raster.corner_radius = request.corner_radius;
        // An open shutter moves the one finished picture along the animation, sample by sample.
        if let Some(mb) = request.motion_blur.as_ref().filter(|m| m.local_times.len() == m.transforms.len()) {
            raster.sample_transforms = mb
                .transforms
                .iter()
                .zip(&mb.local_times)
                .map(|(base, t)| placed_at(frame, &text, *t, duration).layer_transform(base, canvas, false))
                .collect();
        }
        Some(raster)
    }

    /// One worker thread.
    fn run(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if queue.stop {
                return;
            }
            #[cfg(test)]
            if self.held.load(std::sync::atomic::Ordering::SeqCst) {
                drop(queue);
                std::thread::sleep(std::time::Duration::from_millis(1));
                queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let job = queue.next(&self.kept().animated);
            match job {
                Some(job) => {
                    drop(queue);
                    self.work_on(&job);
                    queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                    self.done.notify_all();
                }
                None => queue = self.work.wait(queue).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }

    /// Draws the picture of `job` unless it is kept or another worker draws it.
    fn work_on(&self, job: &Job) {
        let canvas = job.canvas.as_ref();
        match &job.ask {
            Ask::Caption(c) => {
                let canvas = canvas.layout_format();
                self.draw_text_for(job, &c.reference, c.local_time, c.duration, &canvas);
            }
            Ask::Layer(r) => match r.generator.as_ref().map(|g| (g.kind.as_str(), g.payload.len())) {
                Some((GeneratorRef::SHAPE, _)) => {
                    if let Some(style) = &r.shape {
                        self.draw_once(job, self.shape_key(r.clip, style), || draw_shape(style));
                    }
                }
                Some((LOTTIE_KIND, length)) => {
                    let Some(lottie) = &self.lottie else { return };
                    let key = lottie.frame_key(r, canvas);
                    self.kept().lottie_open.insert((r.clip, length), key.is_some());
                    if let Some(key) = key {
                        self.draw_once(job, hash_of(&key), || {
                            count_draw();
                            draw_lottie(lottie.portable_frame(r, canvas))
                        });
                    }
                }
                _ => {
                    if let Some(text) = text_of(r) {
                        let duration = r.clip_duration.unwrap_or(Time::ZERO);
                        self.draw_text_for(job, &text, r.local_time, duration, canvas);
                    }
                }
            },
        }
    }

    fn draw_text_for(&self, job: &Job, text: &GeneratorRef, local: Time, duration: Time, canvas: &SequenceFormat) {
        let Some((_, key)) = self.text_key(text, local, duration, canvas) else { return };
        self.draw_once(job, key, || {
            self.text_draws.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            count_draw();
            match TextGenerator::portable_frame(text, local, duration, canvas, 1.0, None) {
                Ok(Some(mut f)) => {
                    let pixels = std::mem::take(&mut Arc::make_mut(&mut f.picture).pixels);
                    (Shown::Text(f), Arc::new(pixels))
                }
                _ => (Shown::Nothing, Arc::default()),
            }
        });
    }

    fn draw_once(&self, job: &Job, key: u64, draw: impl FnOnce() -> (Shown, Arc<Vec<f32>>)) {
        if self.kept().animated.need(key, job.frame) {
            return;
        }
        if !self.queue.lock().unwrap_or_else(PoisonError::into_inner).drawing.insert(key) {
            return;
        }
        // Another worker may have finished it between the two looks.
        if !self.kept().animated.need(key, job.frame) {
            let (shown, exact) = draw();
            let half = (!exact.is_empty()).then(|| Arc::new(half_pixels(&exact)));
            self.kept().animated.insert(key, shown, Pixels { exact: Arc::default(), half }, Some(job.frame));
        }
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).drawing.remove(&key);
    }

    /// Every announced picture is drawn (tests): the workers have caught up.
    #[cfg(test)]
    pub(super) fn wait_until_drawn(&self) {
        while !self.queue.lock().unwrap().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Runs `f` while the workers cannot finish anything (tests): every other picture is late.
    #[cfg(test)]
    pub(super) fn shared_queue_blocked(&self, f: impl FnOnce()) {
        self.held.store(true, std::sync::atomic::Ordering::SeqCst);
        f();
        self.held.store(false, std::sync::atomic::Ordering::SeqCst);
        self.work.notify_all();
    }

    /// Layers whose picture was not ready when the playing composite asked: the last one was shown again.
    pub fn misses(&self) -> u64 {
        self.misses.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Times the playing composite waited for the first picture of a layer (there was none to show again).
    pub fn waits(&self) -> u64 {
        self.waits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Waits until a worker has the first picture of a layer; `None` when that takes longer than `FIRST_PICTURE_WAIT`.
    fn wait_for(&self, look: impl Fn() -> Look) -> Option<Look> {
        self.waits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let end = std::time::Instant::now() + FIRST_PICTURE_WAIT;
        loop {
            match look() {
                Look::Miss => {}
                found => return Some(found),
            }
            let left = end.checked_duration_since(std::time::Instant::now())?;
            let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            // Short slices: a picture finished between the look and this wait must not be slept over.
            drop(self.done.wait_timeout(queue, left.min(std::time::Duration::from_millis(2))));
        }
    }
}

/// The longest a playing composite waits for the first picture of a layer before it draws it itself: never a hole.
const FIRST_PICTURE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

fn draw_lottie(frame: LottieFrame) -> (Shown, Arc<Vec<f32>>) {
    let LottieFrame::Picture { width, height, pixels, .. } = frame else { return (Shown::Nothing, Arc::default()) };
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(w), Ok(h)) => {
            let shown = Shown::Flat { width: w, height: h, layer_width: width as f64, layer_height: height as f64 };
            (shown, Arc::new(pixels))
        }
        _ => (Shown::Nothing, Arc::default()),
    }
}

impl RasterProvider for LayerRasters {
    fn layer(&self, request: &LayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        if !super::core::play_trace() {
            return self.layer_drawn(request, canvas);
        }
        let started = std::time::Instant::now();
        let out = self.layer_drawn(request, canvas);
        let ms = started.elapsed().as_secs_f64() * 1e3;
        if ms > 1.0 {
            let thread = std::thread::current();
            sq_os::errln!(
                "[play-trace] {:.3}s slow raster {} ms kind {} clip {:?} local {:?} on {}",
                super::core::trace_clock(),
                ms.round(),
                request.generator.as_ref().map_or("-", |g| g.kind.as_str()),
                request.clip,
                request.local_time,
                thread.name().unwrap_or("?")
            );
        }
        out
    }

    fn layer_ahead(&self, request: &LayerRequest, canvas: &SequenceFormat, frame_duration: Time) -> usize {
        self.draw_title_ahead(request, canvas, frame_duration)
    }

    fn is_offline(&self, request: &LayerRequest, canvas: &SequenceFormat) -> bool {
        let Some(reference) = request.generator.as_ref() else { return false };
        match reference.kind.as_str() {
            // The key needs the document, not the picture: nothing is drawn to answer this.
            LOTTIE_KIND => self.lottie.as_ref().is_some_and(|l| {
                let known = self.kept().lottie_open.get(&(request.clip, reference.payload.len())).copied();
                known.unwrap_or_else(|| l.frame_key(request, canvas).is_some()).not()
            }),
            DATE_STAMP_KIND => DateStampText::text_ref(reference).is_none(),
            _ => false,
        }
    }

    /// The caption raster about its text center, at the caption box's position.
    fn caption(&self, layer: &CaptionLayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        self.caption_drawn(layer, canvas)
    }

    fn layer_playing(&self, request: &LayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        let look = match self.look(request, canvas) {
            Look::Miss => {
                self.misses.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let frame = self.queue.lock().unwrap_or_else(PoisonError::into_inner).playhead();
                let ask = Ask::Layer(Box::new(request.clone()));
                let queued = self.push(Job { ask, canvas: Arc::new(canvas.clone()), frame, urgent: true });
                if super::core::play_trace() {
                    let kind = request.generator.as_ref().map_or("-", |g| g.kind.as_str());
                    let at = super::core::trace_clock();
                    sq_os::errln!("[play-trace] {at:.3}s raster MISS {kind} clip {:?} frame {frame}", request.clip);
                }
                let last = self.kept().last.get(&request.clip).cloned();
                match last {
                    Some((shown, pixels, id, _)) => return Shared::place(&shown, &pixels, id, request, canvas),
                    None => queued.then(|| self.wait_for(|| self.look(request, canvas))).flatten(),
                }
            }
            found => Some(found),
        };
        match look {
            Some(Look::Hit(shown, pixels, id)) => {
                let raster = Shared::place(&shown, &pixels, id, request, canvas);
                let frame = self.queue.lock().unwrap_or_else(PoisonError::into_inner).playhead();
                let mut kept = self.kept();
                kept.last.insert(request.clip, (shown, pixels, id, frame));
                // Clips that left the screen give their picture back.
                kept.last.retain(|_, l| (l.3 - frame).abs() <= LAST_FRAMES);
                raster
            }
            Some(_) => None,
            None => self.layer(request, canvas),
        }
    }

    fn caption_playing(&self, layer: &CaptionLayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        let layout = canvas.layout_format();
        let look = || self.look_text(&layer.reference, layer.local_time, layer.duration, &layout);
        let found = match look() {
            Look::Miss => {
                // Every word is a ref of its own, so there is no last picture of this one.
                self.misses.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let frame = self.queue.lock().unwrap_or_else(PoisonError::into_inner).playhead();
                let ask = Ask::Caption(Box::new(layer.clone()));
                let queued = self.push(Job { ask, canvas: Arc::new(canvas.clone()), frame, urgent: true });
                queued.then(|| self.wait_for(look)).flatten()
            }
            found => Some(found),
        };
        match found {
            Some(Look::Hit(Shown::Text(frame), pixels, slot)) => {
                let base = ClipTransform { position: layer.position, ..ClipTransform::IDENTITY };
                let now = placed_at(&frame, &layer.reference, layer.local_time, layer.duration);
                let mut raster = text_raster(&now, &pixels, slot, &base, &layout, true)?;
                raster.transform.opacity *= layer.opacity;
                Some(raster)
            }
            Some(_) => None,
            None => self.caption(layer, canvas),
        }
    }

    fn draws_window(&self) -> bool {
        true
    }

    fn ahead_steps(&self, frame: i64, rate: PlaybackRate) -> std::ops::Range<i64> {
        // Faster than double speed the window would be drawn for frames nobody sees.
        let fast = i64::from(rate.num()).abs() > 2 * i64::from(rate.den());
        let direction = if rate.num() < 0 { -1 } else { 1 };
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let steps = queue.play_at(frame, direction);
        if fast {
            queue.restart();
        }
        self.kept().animated.play_at(frame, direction);
        drop(queue);
        self.work.notify_all();
        if fast { 0..0 } else { steps }
    }

    fn prepare(
        &self,
        layers: Vec<LayerRequest>,
        captions: Vec<CaptionLayerRequest>,
        canvas: &SequenceFormat,
        frame: i64,
    ) {
        let canvas = Arc::new(canvas.clone());
        let layers = layers.into_iter().map(|l| Ask::Layer(Box::new(l)));
        for ask in layers.chain(captions.into_iter().map(|c| Ask::Caption(Box::new(c)))) {
            self.push(Job { ask, canvas: Arc::clone(&canvas), frame, urgent: false });
        }
    }

    fn restart_ahead(&self) {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).restart();
    }
}

impl Shared {
    fn caption_drawn(&self, layer: &CaptionLayerRequest, canvas: &SequenceFormat) -> Option<Raster> {
        let canvas = canvas.layout_format();
        let base = ClipTransform { position: layer.position, ..ClipTransform::IDENTITY };
        let (mut raster, _) = self.text(&layer.reference, layer.local_time, layer.duration, &canvas, &base, true)?;
        raster.transform.opacity *= layer.opacity;
        Some(raster)
    }
}

#[cfg(test)]
mod tests {
    use sq_core_graphics::text_animator_model::TextUnitState;

    fn old_key(states: &Option<Vec<TextCharacterState>>) -> u64 {
        let mut k = DefaultHasher::new();
        format!("{states:?}").hash(&mut k);
        k.finish()
    }

    fn new_key(states: &Option<Vec<TextCharacterState>>) -> u64 {
        let mut k = DefaultHasher::new();
        hash_states(states.as_deref(), &mut k);
        k.finish()
    }

    /// Differential: the cheap key and the old `Debug` text key hit the cache for exactly the same pairs of inputs.
    #[test]
    fn the_glyph_state_key_decides_cache_hits_like_the_debug_text_key() {
        use sq_core_model::anchored_animation::TextAnimatorUnit as U;
        let values = [0.0, -0.0, 1.0, 0.5, 1.0 / 3.0, 1e-9, 640.25];
        let units = [None, Some(U::Character), Some(U::Word), Some(U::Line)];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut all: Vec<Option<Vec<TextCharacterState>>> = vec![None, Some(Vec::new())];
        for _ in 0..400 {
            let len = next(3) + 1;
            let mut states = Vec::new();
            for _ in 0..len {
                let mut unit = || TextUnitState {
                    opacity: values[next(values.len())],
                    scale: values[next(values.len())],
                    offset_x: values[next(values.len())],
                    offset_y: values[next(values.len())],
                    blur: values[next(values.len())],
                };
                let (in_state, out_state) = (unit(), unit());
                states.push(TextCharacterState {
                    in_state,
                    out_state,
                    in_unit: units[next(4)],
                    out_unit: units[next(4)],
                });
            }
            all.push(Some(states));
        }
        let copy = all.clone();
        all.extend(copy);
        let mut equal_pairs = 0;
        for a in &all {
            for b in all.iter().step_by(7) {
                let (o, n) = (old_key(a) == old_key(b), new_key(a) == new_key(b));
                assert_eq!(o, n, "{a:?} vs {b:?}");
                equal_pairs += usize::from(o);
            }
        }
        assert!(equal_pairs > 100);
    }

    use super::*;
    use sq_core_effects::effect_transform_stage::MotionBlurSamples;
    use sq_core_model::anchored_animation::{AnimationAnchor, AnimationSet, AnimationTrack, KeyframeTemplate};
    use sq_core_time::{Id, IdSource, Keyframe, KeyframeTrack, SequentialIds};
    use sq_text::text_style::TextStyle;
    use sq_text::text_template::TextTemplate;

    fn canvas() -> SequenceFormat {
        SequenceFormat {
            width: 640,
            height: 360,
            frame_duration: Time::new(1, 25),
            audio_sample_rate: 48_000,
            pixel_aspect_store: None,
            unknown: sq_core_model::UnknownKeys::default(),
        }
    }

    // A title whose In animation scales 3 -> 1 over two seconds blurs through that motion: the Motion samples are all
    // identical (Motion is still), the text animation at each sample time is what differs.
    #[test]
    fn a_text_layers_in_animation_moves_between_its_motion_blur_samples() {
        let mut ids = SequentialIds::default();
        let keys = KeyframeTrack::with_keys(vec![
            Keyframe::new(ids.next_id(), Time::ZERO, 3.0),
            Keyframe::new(ids.next_id(), Time::new(2, 1), 1.0),
        ]);
        let mut anim = KeyframeTemplate::none();
        anim.tracks = vec![AnimationTrack::new("scale".into(), keys)];
        anim.duration = Time::new(2, 1);
        anim.anchor = AnimationAnchor::Start;
        let template = TextTemplate::new("t", "Hello", TextStyle::default());
        let set = AnimationSet::single(Some(&anim));
        let reference = TextGenerator::make_ref(&template, set.as_ref()).expect("ref");
        let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(1), Id::from_u128(2), Time::ZERO);
        r.generator = Some(reference);
        r.local_time = Time::new(1, 1);
        r.clip_duration = Some(Time::new(4, 1));
        r.motion_blur = Some(MotionBlurSamples {
            format: canvas(),
            transforms: vec![ClipTransform::IDENTITY; 2],
            local_times: vec![Time::new(1, 1) - Time::new(1, 50), Time::new(1, 1) + Time::new(1, 50)],
        });
        let raster = LayerRasters::new().layer(&r, &canvas()).expect("raster");
        assert_eq!(raster.sample_transforms.len(), 2);
        assert!(raster.sample_transforms[0].scale.x > raster.sample_transforms[1].scale.x);
    }

    fn shadowed_ref(text: &str, size: f64) -> GeneratorRef {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Packages/SQText/Sources/SQText/Resources/Fonts");
        sq_text::portable_font_match::set_fonts_root(&root);
        let style = TextStyle {
            size,
            shadow: Some(sq_text::text_style::TextShadow::new(sq_text::text_style::RGBAColor::BLACK, 2.0, 3.0, 8.0)),
            ..TextStyle::default()
        };
        TextGenerator::make_ref(&TextTemplate::new("t", text, style), None).expect("ref")
    }

    fn drawn(rasters: &LayerRasters, r: &GeneratorRef, t: Time) -> (Raster, PortableTextFrame) {
        rasters.text(r, t, Time::new(4, 1), &canvas(), &ClipTransform::IDENTITY, false).expect("text")
    }

    // A still title with a blurred shadow is drawn once: later frames share the picture (no CPU blur per frame).
    #[test]
    fn a_still_title_is_drawn_once_and_later_frames_share_its_picture() {
        let rasters = LayerRasters::new();
        let r = shadowed_ref("Hello", 60.0);
        let (a, _) = drawn(&rasters, &r, Time::new(1, 25));
        let (b, _) = drawn(&rasters, &r, Time::new(2, 25));
        assert!(Arc::ptr_eq(&a.pixels, &b.pixels), "second frame reuses the drawn picture");
        assert_eq!(a.key, b.key);
        assert_eq!(*a.pixels, *b.pixels);
    }

    // Changing the text or the style draws a new picture.
    #[test]
    fn changing_text_or_style_draws_a_new_picture() {
        let rasters = LayerRasters::new();
        let (a, _) = drawn(&rasters, &shadowed_ref("Hello", 60.0), Time::ZERO);
        let (b, _) = drawn(&rasters, &shadowed_ref("Hello!", 60.0), Time::ZERO);
        let (c, _) = drawn(&rasters, &shadowed_ref("Hello", 61.0), Time::ZERO);
        assert!(a.key != b.key && a.key != c.key);
        assert!(!Arc::ptr_eq(&a.pixels, &b.pixels) && !Arc::ptr_eq(&a.pixels, &c.pixels));
    }

    /// Two threads draw the same title while a third fills the kept pictures past `KEPT` (which evicts the oldest): every raster
    /// has pixels (a drawer once took the cleared, empty picture of a frame that shared its predecessor's).
    #[test]
    fn concurrent_draws_of_one_title_never_give_an_empty_picture() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Packages/SQText/Sources/SQText/Resources/Fonts");
        sq_text::portable_font_match::set_fonts_root(&root);
        let make = |text: &str| {
            let style = TextStyle { size: 20.0, ..TextStyle::default() };
            TextGenerator::make_ref(&TextTemplate::new("Title", text, style), None).expect("ref")
        };
        let rasters = Arc::new(LayerRasters::new());
        let canvas = canvas();
        let base = ClipTransform::IDENTITY;
        let shared = make("LOWER THIRD");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let filler = {
            let (r, c, b, stop) = (Arc::clone(&rasters), canvas.clone(), base, Arc::clone(&stop));
            let refs: Vec<_> = (0..(KEPT + 20)).map(|i| make(&format!("FILL {i}"))).collect();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for x in &refs {
                        let _ = r.text(x, Time::ZERO, Time::seconds(3), &c, &b, false);
                    }
                }
            })
        };
        let drawers: Vec<_> = (0..2)
            .map(|_| {
                let (r, c, b, g) = (Arc::clone(&rasters), canvas.clone(), base, shared.clone());
                std::thread::spawn(move || {
                    for _ in 0..150 {
                        let (raster, _) = r.text(&g, Time::ZERO, Time::seconds(3), &c, &b, false).expect("drawn");
                        assert!(!raster.pixels.is_empty(), "an empty picture was returned");
                    }
                })
            })
            .collect();
        for d in drawers {
            d.join().expect("drawer");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        filler.join().expect("filler");
    }

    fn animated_ref(text: &str) -> GeneratorRef {
        use sq_core_model::anchored_animation::TextAnimator;
        let animator: TextAnimator = serde_json::from_str(
            r#"{"effect":"fade","unit":"character","duration":{"value":1,"timescale":2},"stagger":{"value":1,"timescale":10}}"#,
        )
        .expect("animator");
        let mut anim = KeyframeTemplate::none();
        anim.duration = Time::new(2, 1);
        anim.text_animator = Some(animator);
        let set = AnimationSet::single(Some(&anim));
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Packages/SQText/Sources/SQText/Resources/Fonts");
        sq_text::portable_font_match::set_fonts_root(&root);
        let template = TextTemplate::new("t", text, TextStyle { size: 20.0, ..TextStyle::default() });
        TextGenerator::make_ref(&template, set.as_ref()).expect("ref")
    }

    /// The same race with a character-animated title: its frames carry glyph states, drawn at changing times while the
    /// kept pictures are evicted by other slots.
    #[test]
    fn concurrent_draws_of_one_animated_title_never_give_an_empty_picture() {
        let rasters = Arc::new(LayerRasters::new());
        let canvas = canvas();
        let base = ClipTransform::IDENTITY;
        let shared = animated_ref("LOWER THIRD");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let filler = {
            let (r, c, b, stop) = (Arc::clone(&rasters), canvas.clone(), base, Arc::clone(&stop));
            let refs: Vec<_> = (0..(KEPT + 20)).map(|i| animated_ref(&format!("FILL {i}"))).collect();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for x in &refs {
                        let _ = r.text(x, Time::new(1, 4), Time::seconds(3), &c, &b, false);
                    }
                }
            })
        };
        let drawers: Vec<_> = (0..2)
            .map(|d| {
                let (r, c, b, g) = (Arc::clone(&rasters), canvas.clone(), base, shared.clone());
                std::thread::spawn(move || {
                    for i in 0..100 {
                        let at = Time::new((i + d * 7) % 40, 25);
                        let (raster, _) = r.text(&g, at, Time::seconds(3), &c, &b, false).expect("drawn");
                        assert!(!raster.pixels.is_empty(), "an empty picture was returned");
                    }
                })
            })
            .collect();
        for d in drawers {
            d.join().expect("drawer");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        filler.join().expect("filler");
    }

    /// A title drawn ahead survives the caption cues (one slot each) drawn after it: the least recently stored slot goes
    /// first, never everything at once (the real project redrew its warmed titles inside the composite).
    #[test]
    fn a_picture_drawn_ahead_survives_other_titles_drawn_after_it() {
        let rasters = LayerRasters::new();
        let first = shadowed_ref("AHEAD", 60.0);
        let (a, _) = drawn(&rasters, &first, Time::ZERO);
        for i in 0..40 {
            drawn(&rasters, &shadowed_ref(&format!("CUE {i}"), 20.0), Time::ZERO);
        }
        let (b, _) = drawn(&rasters, &first, Time::ZERO);
        assert!(Arc::ptr_eq(&a.pixels, &b.pixels), "the picture drawn ahead was thrown away");
    }

    /// The kept pictures stay within the count limit however many slots are drawn.
    #[test]
    fn the_kept_pictures_stay_within_the_limit() {
        let rasters = LayerRasters::new();
        for i in 0..(KEPT * 3) {
            drawn(&rasters, &shadowed_ref(&format!("N {i}"), 20.0), Time::ZERO);
        }
        let kept = rasters.kept.lock().unwrap();
        assert!(kept.frames.len() <= KEPT && kept.used.len() == kept.frames.len());
    }

    /// A picture drawn again after it was evicted is the same picture (the cache changes timing, never pixels).
    #[test]
    fn an_evicted_picture_is_drawn_again_with_the_same_pixels() {
        let rasters = LayerRasters::new();
        let first = shadowed_ref("AGAIN", 40.0);
        let (a, _) = drawn(&rasters, &first, Time::ZERO);
        for i in 0..(KEPT * 2) {
            drawn(&rasters, &shadowed_ref(&format!("F {i}"), 20.0), Time::ZERO);
        }
        let (b, _) = drawn(&rasters, &first, Time::ZERO);
        assert!(!Arc::ptr_eq(&a.pixels, &b.pixels), "it was evicted");
        assert_eq!(*a.pixels, *b.pixels);
        assert_eq!(a.key, b.key);
    }
    /// Guard M2: the animation pictures never hold more than their byte limit, whatever is put in, and the count of
    /// bytes is the sum of what is kept.
    #[test]
    fn the_animated_pictures_stay_within_the_byte_limit() {
        let (frame, _) = {
            let rasters = LayerRasters::new();
            let (_, f) = drawn(&rasters, &shadowed_ref("B", 20.0), Time::ZERO);
            (f, ())
        };
        let mut kept = Store::default();
        kept.limit = 10_000;
        for key in 0..200u64 {
            let pixels = Pixels::exact(Arc::new(vec![0.0; 100 + (key as usize % 7) * 90]));
            kept.insert(key, Shown::Text(frame.clone()), pixels, None);
            let sum: usize = kept.pictures.values().map(|e| e.pixels.bytes()).sum();
            assert_eq!(kept.bytes, sum);
            assert!(kept.bytes <= kept.limit, "{} bytes kept, limit {}", kept.bytes, kept.limit);
            assert!(kept.pictures.contains_key(&key), "the newest picture stays");
        }
        kept.insert(999, Shown::Text(frame), Pixels::exact(Arc::new(vec![0.0; 5_000])), None);
        assert!(!kept.pictures.contains_key(&999), "a picture over the whole limit is not kept");
        const { assert!(ANIMATED_BYTES <= 512 << 20, "the limit of the app is a decision, not an accident") };
    }

    /// Differential M2: every frame of an animated title found in the kept pictures (second pass) has exactly the
    /// pixels of a draw without any kept animation pictures (limit 0: every frame drawn fresh, the old path).
    #[test]
    fn a_kept_animation_frame_shows_the_pixels_of_a_fresh_draw() {
        use super::super::title_frames_check::{play_once, title_timeline};
        let tl = title_timeline("SAME");
        let kept = LayerRasters::new();
        play_once(&kept, &tl);
        let draws = kept.text_draws();
        let again = play_once(&kept, &tl);
        assert_eq!(kept.text_draws(), draws, "the second pass draws nothing");
        let fresh = LayerRasters::new();
        fresh.kept.lock().unwrap().animated.limit = 0;
        let drawn_fresh = play_once(&fresh, &tl);
        assert!(fresh.text_draws() > draws / 2 && fresh.kept.lock().unwrap().animated.pictures.is_empty());
        assert_eq!(again.len(), drawn_fresh.len());
        for (n, (a, b)) in again.iter().zip(&drawn_fresh).enumerate() {
            assert!(a.iter().zip(b.iter()).all(|(x, y)| x.to_bits() == y.to_bits()), "frame {n} differs");
        }
    }

    /// The draw-ahead leaves nothing of the animation for the composite: after it, playing the clip draws at most the
    /// resting picture.
    #[test]
    fn title_frames_drawn_ahead_are_not_drawn_again_when_played() {
        use super::super::title_frames_check::{play_once, title_timeline};
        use sq_core_effects::evaluation::{LayerHooks, TimelineEvaluation};
        let tl = title_timeline("AHEAD");
        let rasters = LayerRasters::new();
        let mut first = tl
            .video_layers(Time::ZERO, &|_| None, &LayerHooks::plain(), None)
            .into_iter()
            .find(|l| l.generator.is_some())
            .expect("title");
        first.clip_duration = Some(Time::seconds(2));
        let ahead = rasters.draw_title_ahead(&first, &tl.format, tl.frame_duration());
        assert!(ahead >= 9, "{ahead} frames drawn ahead");
        assert_eq!(rasters.text_draws(), ahead as u64);
        play_once(&rasters, &tl);
        assert!(
            rasters.text_draws() - ahead as u64 <= 1,
            "{} pictures drawn while playing",
            rasters.text_draws() - ahead as u64
        );
        assert_eq!(rasters.draw_title_ahead(&first, &tl.format, tl.frame_duration()), 0, "all kept: nothing to draw");
    }

    /// MAC-WARM: play, jump back, play again. The second play's draw-ahead finds a title's animation pictures kept from the
    /// first play and draws nothing; those pictures must then count as used, or the next title's draws push exactly
    /// them out (the oldest by LRU) before the playhead arrives and the composite draws them on the render thread
    /// (Dreh 26.11 warm: 33-70 ms composites at every title start).
    #[test]
    fn a_title_found_kept_by_the_draw_ahead_is_not_the_next_to_be_evicted() {
        use super::super::title_frames_check::{play_once, title_timeline};
        use sq_core_effects::evaluation::{LayerHooks, TimelineEvaluation};
        let first_layer = |tl: &sq_core_model::Timeline| {
            let mut l = tl
                .video_layers(Time::ZERO, &|_| None, &LayerHooks::plain(), None)
                .into_iter()
                .find(|l| l.generator.is_some())
                .expect("title");
            l.clip_duration = Some(Time::seconds(2));
            l
        };
        let (tl_a, tl_b, tl_c) = (title_timeline("AAAA"), title_timeline("BBBB"), title_timeline("CCCC"));
        let rasters = LayerRasters::new();
        // Play 1: A, then B (A is the older).
        for tl in [&tl_a, &tl_b] {
            rasters.draw_title_ahead(&first_layer(tl), &tl.format, tl.frame_duration());
        }
        // The cache holds two titles and a little more: a third title's pictures push out one title's worth.
        let two = rasters.kept.lock().unwrap().animated.bytes;
        rasters.kept.lock().unwrap().animated.limit = two + two / 10;
        // Play 2, A's start: the draw-ahead finds all of A kept.
        assert_eq!(rasters.draw_title_ahead(&first_layer(&tl_a), &tl_a.format, tl_a.frame_duration()), 0);
        // C draws its pictures (the next title's draw-ahead).
        rasters.draw_title_ahead(&first_layer(&tl_c), &tl_c.format, tl_c.frame_duration());
        let before = rasters.text_draws();
        play_once(&rasters, &tl_a);
        assert!(rasters.text_draws() - before <= 1, "{} of A's pictures drawn again", rasters.text_draws() - before);
    }

    /// A look-ahead window larger than the cache keeps its NEAR end: the title's first pictures are the newest, the far ones
    /// go first (reviewer of c3f91ec07: plans run near to far, ascending stamps gave the nearest picture the oldest one).
    #[test]
    fn a_window_larger_than_the_cache_keeps_the_nearest_pictures() {
        use super::super::title_frames_check::title_timeline;
        use sq_core_effects::evaluation::{LayerHooks, TimelineEvaluation};
        let tl = title_timeline("NEAR");
        let mut first = tl
            .video_layers(Time::ZERO, &|_| None, &LayerHooks::plain(), None)
            .into_iter()
            .find(|l| l.generator.is_some())
            .expect("title");
        first.clip_duration = Some(Time::seconds(2));
        let rasters = LayerRasters::new();
        rasters.draw_title_ahead(&first, &tl.format, tl.frame_duration());
        let (bytes, count) = {
            let k = rasters.kept.lock().unwrap();
            (k.animated.bytes, k.animated.pictures.len())
        };
        // The cache now holds 60 % of the title; the look-ahead runs again (all kept), then one more picture arrives.
        rasters.kept.lock().unwrap().animated.limit = bytes * 6 / 10;
        assert_eq!(rasters.draw_title_ahead(&first, &tl.format, tl.frame_duration()), 0);
        {
            let mut k = rasters.kept.lock().unwrap();
            let any = k.animated.pictures.values().next().map(|e| e.shown.clone()).expect("a picture");
            k.animated.insert(u64::MAX, any, Pixels::exact(Arc::new(vec![0.0; 4])), None);
            assert!(k.animated.pictures.len() < count, "nothing was evicted");
        }
        let before = rasters.text_draws();
        rasters.layer(&first, &tl.format).expect("a picture");
        assert_eq!(rasters.text_draws(), before, "the nearest (first) picture was evicted before the far ones");
    }
}
