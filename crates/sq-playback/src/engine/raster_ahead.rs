// SPDX-License-Identifier: GPL-3.0-or-later
//! What `LayerRasters` keeps and draws ahead of the playhead: the store of drawn pictures (texts, shapes, Lottie frames) and
//! the queue of the worker threads. The engine announces the layers of every frame of a rolling window before it shows them
//! (`RasterProvider::prepare`), always with the very requests the composite will ask for, so keyframes, speed changes, loops
//! and all kinds of drawn layers go one way. Frames are timeline frame numbers; "distance" is counted in play direction.

use super::caption_plan::CaptionLayerRequest;
use super::layer_rasters::ANIMATED_BYTES;
use sq_core_effects::evaluation::LayerRequest;
use sq_core_model::SequenceFormat;
use sq_text::text_generator_portable::PortableTextFrame;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

/// Frames announced ahead of the playhead (3 s at 30 fps): a title draws at 20 to 70 ms per picture on two to four threads,
/// so an animation of a second is done before it starts. The bytes kept end the window earlier when pictures are large.
pub(super) const WINDOW: i64 = 90;
/// Most frames announced at once: after a jump the window fills over a few composites instead of planning 90 frames in one.
const STEP: i64 = 8;
/// A picture this near is drawn even when the store is full of others needed later.
const NEAR: i64 = 6;

/// A drawn picture without its pixels.
#[derive(Clone)]
pub(super) enum Shown {
    Text(PortableTextFrame),
    /// A shape or Lottie frame: placed by the request alone.
    Flat {
        width: u32,
        height: u32,
        layer_width: f64,
        layer_height: f64,
    },
    /// Drawn, and there is nothing to see (empty text).
    Nothing,
}

/// The pixels of a kept picture. `exact` is what paused pictures and export use; `half` (half floats, half the bytes) is what
/// the window draws for playback only.
#[derive(Clone, Default)]
pub(super) struct Pixels {
    pub exact: Arc<Vec<f32>>,
    pub half: Option<Arc<Vec<u16>>>,
}

impl Pixels {
    pub fn exact(pixels: Arc<Vec<f32>>) -> Pixels {
        Pixels { exact: pixels, half: None }
    }

    pub fn bytes(&self) -> usize {
        self.exact.len() * 4 + self.half.as_ref().map_or(0, |h| h.len() * 2)
    }
}

pub(super) struct Entry {
    pub shown: Shown,
    pub pixels: Pixels,
    pub used: u64,
    /// The first and last announced frame that shows it.
    needed: Option<(i64, i64)>,
}

impl Entry {
    fn distance(&self, playhead: i64, direction: i64) -> Option<i64> {
        let (a, b) = self.needed?;
        let (a, b) = ((a - playhead) * direction, (b - playhead) * direction);
        let (near, far) = (a.min(b), a.max(b));
        (far >= 0 && near <= WINDOW).then_some(near.max(0))
    }
}

/// Every distinct picture drawn ahead or animated, by picture identity: the same key always has the same pixels, so a hit
/// shows exactly what a fresh draw would. Past `limit` bytes the pictures no announced frame needs go first (least recently
/// used), then the ones needed last.
pub(super) struct Store {
    pub pictures: HashMap<u64, Entry>,
    pub bytes: usize,
    pub limit: usize,
    clock: u64,
    playhead: i64,
    direction: i64,
}

impl Default for Store {
    fn default() -> Self {
        Store { pictures: HashMap::new(), bytes: 0, limit: ANIMATED_BYTES, clock: 0, playhead: 0, direction: 1 }
    }
}

impl Store {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The picture for playback, in whatever precision it is kept.
    pub fn playing(&mut self, key: u64) -> Option<(Shown, Pixels)> {
        let clock = self.tick();
        self.pictures.get_mut(&key).map(|e| {
            e.used = clock;
            (e.shown.clone(), e.pixels.clone())
        })
    }

    /// The picture when its exact pixels are kept.
    pub fn exact(&mut self, key: u64) -> Option<(Shown, Arc<Vec<f32>>)> {
        self.playing(key).filter(|(s, p)| matches!(s, Shown::Nothing) || !p.exact.is_empty()).map(|(s, p)| (s, p.exact))
    }

    /// Marks a kept picture as used now (a draw-ahead found it: the playhead is about to need it).
    pub fn touch(&mut self, key: u64) {
        let clock = self.tick();
        if let Some(e) = self.pictures.get_mut(&key) {
            e.used = clock;
        }
    }

    /// Notes that the announced `frame` shows the picture. False when it is not kept.
    pub fn need(&mut self, key: u64, frame: i64) -> bool {
        let clock = self.tick();
        let Some(e) = self.pictures.get_mut(&key) else { return false };
        let live = e.distance(self.playhead, self.direction).is_some();
        e.used = clock;
        e.needed = Some(match e.needed {
            Some((a, b)) if live => (a.min(frame), b.max(frame)),
            _ => (frame, frame),
        });
        true
    }

    /// Frames until the picture is needed (0 = now); `None` when no frame of the window needs it.
    fn distance(&self, e: &Entry) -> Option<i64> {
        e.distance(self.playhead, self.direction)
    }

    /// Keeps the picture. Exact pixels replace half ones; nothing replaces exact ones. A picture larger than the whole limit
    /// is not kept at all.
    pub fn insert(&mut self, key: u64, shown: Shown, pixels: Pixels, frame: Option<i64>) {
        let size = pixels.bytes();
        let kept = self.pictures.get(&key);
        if size > self.limit || kept.is_some_and(|e| !e.pixels.exact.is_empty() || pixels.exact.is_empty()) {
            return;
        }
        let needed = kept.and_then(|e| e.needed).or(frame.map(|f| (f, f)));
        let used = self.tick();
        if let Some(old) = self.pictures.insert(key, Entry { shown, pixels, used, needed }) {
            self.bytes -= old.pixels.bytes();
        }
        self.bytes += size;
        while self.bytes > self.limit {
            let out = self
                .pictures
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, e)| match self.distance(e) {
                    None => (0, e.used),
                    Some(d) => (1, u64::MAX - d as u64),
                })
                .map(|(k, _)| *k);
            let Some(out) = out else { break };
            if let Some(e) = self.pictures.remove(&out) {
                self.bytes -= e.pixels.bytes();
            }
        }
    }

    /// True when the pictures the coming frames need fill the store: drawing further ahead would push them out.
    fn is_full_of_coming(&self) -> bool {
        let coming: usize =
            self.pictures.values().filter(|e| self.distance(e).is_some()).map(|e| e.pixels.bytes()).sum();
        coming >= self.limit / 4 * 3
    }

    pub fn play_at(&mut self, playhead: i64, direction: i64) {
        (self.playhead, self.direction) = (playhead, direction);
    }
}

/// A layer to draw.
pub(super) enum Ask {
    Layer(Box<LayerRequest>),
    Caption(Box<CaptionLayerRequest>),
}

pub(super) struct Job {
    pub ask: Ask,
    pub canvas: Arc<SequenceFormat>,
    pub frame: i64,
    /// The render thread missed it: before everything else.
    pub urgent: bool,
}

/// What the worker threads have to do.
#[derive(Default)]
pub(super) struct Queue {
    jobs: Vec<Job>,
    playhead: i64,
    /// Play direction; 0 before the first frame.
    direction: i64,
    /// The last frame announced, in play direction.
    announced: i64,
    /// Pictures being drawn: two frames that show the same one draw it once.
    pub drawing: HashSet<u64>,
    pub workers: usize,
    pub stop: bool,
}

impl Queue {
    /// Moves the playhead to `frame`; the steps (in play direction, 0 = `frame` itself) the engine should announce now. A
    /// jump starts the window again.
    pub fn play_at(&mut self, frame: i64, direction: i64) -> Range<i64> {
        let moved = (frame - self.playhead) * direction;
        let ahead = (self.announced - frame) * direction;
        if self.direction != direction || moved < 0 || ahead < -1 {
            self.restart();
            self.announced = frame - direction;
        }
        (self.playhead, self.direction) = (frame, direction);
        self.jobs.retain(|j| j.urgent || (j.frame - frame) * direction >= 0);
        let first = (self.announced - frame) * direction + 1;
        let end = (first + STEP).min(WINDOW + 1).max(first);
        self.announced = frame + (end - 1) * direction;
        first..end
    }

    /// Forgets what was announced (a jump, an edit).
    pub fn restart(&mut self) {
        self.jobs.retain(|j| j.urgent);
        self.direction = 0;
    }

    pub fn playhead(&self) -> i64 {
        self.playhead
    }

    pub fn push(&mut self, job: Job) {
        self.jobs.push(job);
    }

    /// The next job: a miss, else the nearest frame. `None` = nothing to do now.
    pub fn next(&mut self, store: &Store) -> Option<Job> {
        let direction = if self.direction == 0 { 1 } else { self.direction };
        let away = |j: &Job| if j.urgent { -1 } else { (j.frame - self.playhead) * direction };
        let i = (0..self.jobs.len()).min_by_key(|i| away(&self.jobs[*i]))?;
        if away(&self.jobs[i]) > NEAR && store.is_full_of_coming() {
            return None;
        }
        Some(self.jobs.swap_remove(i))
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty() && self.drawing.is_empty()
    }
}

/// The half floats of a picture: what an 11-bit mantissa keeps of light values that end in a half-float canvas anyway.
pub(super) fn half_pixels(pixels: &[f32]) -> Vec<u16> {
    use half::slice::{HalfBitsSliceExt, HalfFloatSliceExt};
    let mut out = vec![0u16; pixels.len()];
    out.reinterpret_cast_mut::<half::f16>().convert_from_f32_slice(pixels);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(frame: i64, urgent: bool) -> Job {
        let c = CaptionLayerRequest {
            reference: sq_core_model::GeneratorRef { kind: "text".into(), payload: Vec::new(), payload_version: 1 },
            position: sq_core_time::Vec2::new(0.0, 0.0),
            local_time: sq_core_time::Time::ZERO,
            duration: sq_core_time::Time::ZERO,
            opacity: 1.0,
        };
        let canvas = Arc::new(SequenceFormat::new(sq_core_time::Time::new(1, 30)));
        Job { ask: Ask::Caption(Box::new(c)), canvas, frame, urgent }
    }

    /// Playing announces every frame of the window exactly once; a jump starts it again at the new place.
    #[test]
    fn every_frame_is_announced_once_and_a_jump_starts_the_window_again() {
        for direction in [1i64, -1] {
            let mut q = Queue::default();
            let mut seen = Vec::new();
            for n in 0..200 {
                let frame = 1000 + n * direction;
                seen.extend(q.play_at(frame, direction).map(|s| frame + s * direction));
            }
            let want: Vec<i64> = (0..seen.len() as i64).map(|n| 1000 + n * direction).collect();
            assert_eq!(seen, want);
            assert_eq!((seen.last().unwrap() - (1000 + 199 * direction)) * direction, WINDOW, "the window is full");
            assert_eq!(q.play_at(5000, direction), 0..STEP, "a jump");
            q.restart();
            assert_eq!(q.play_at(5001, direction), 0..STEP, "an edit");
            assert_eq!(q.play_at(5001, -direction), 0..STEP, "the other direction");
        }
    }

    /// A miss goes first, then the nearest frame, whatever order they came in; frames behind the playhead are dropped.
    #[test]
    fn the_nearest_frame_is_drawn_first_and_a_miss_before_it() {
        let (mut q, store) = (Queue::default(), Store::default());
        q.play_at(10, 1);
        for f in [30, 12, 50, 11, 20] {
            q.push(job(f, false));
        }
        q.push(job(10, true));
        q.play_at(12, 1);
        let order: Vec<i64> = std::iter::from_fn(|| q.next(&store)).map(|j| j.frame).collect();
        assert_eq!(order, [10, 12, 20, 30, 50]);
    }

    fn picture(floats: usize) -> Pixels {
        Pixels::exact(Arc::new(vec![0.0; floats]))
    }

    /// Pictures larger than the store allows for the whole window: the near ones are drawn and stay, the far ones wait until
    /// the playhead has passed some, and nothing the coming frames need is pushed out by something needed later.
    #[test]
    fn a_window_larger_than_the_store_keeps_the_near_end_and_waits_with_the_far_one() {
        let mut store = Store { limit: 4000 * 10, ..Store::default() };
        let mut q = Queue::default();
        let mut shown = 0;
        for playhead in 0..60 {
            q.play_at(playhead, 1).for_each(|s| q_push(&mut q, playhead + s));
            store.play_at(playhead, 1);
            while let Some(j) = q.next(&store) {
                if !store.need(j.frame as u64, j.frame) {
                    store.insert(j.frame as u64, Shown::Nothing, picture(1000), Some(j.frame));
                }
            }
            assert!(store.bytes <= store.limit);
            shown += i32::from(store.playing(playhead as u64).is_some());
        }
        assert_eq!(shown, 60, "every frame found its picture");
    }

    fn q_push(q: &mut Queue, frame: i64) {
        q.push(job(frame, false));
    }

    /// Exact pixels take the place of half ones, never the other way round.
    #[test]
    fn exact_pixels_replace_half_ones_and_stay() {
        let mut store = Store::default();
        let half = || Pixels { exact: Arc::default(), half: Some(Arc::new(vec![0; 40])) };
        store.insert(1, Shown::Nothing, half(), Some(3));
        assert_eq!(store.bytes, 80);
        store.insert(1, Shown::Nothing, picture(40), None);
        store.insert(1, Shown::Nothing, half(), Some(4));
        assert_eq!(store.bytes, 160);
        assert!(store.playing(1).is_some_and(|(_, p)| p.exact.len() == 40 && p.half.is_none()));
    }
}
