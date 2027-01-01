// SPDX-License-Identifier: GPL-3.0-or-later
//! A stabilized clip is prepared when the timeline arrives and is never shown unwarped while its data loads.

use super::handle::GyroHook;
use super::testkit::{Rig, clip, id, timeline};
use sq_core_masks::stabilize_effect::{GyroflowOptions, STABILIZE_KIND, STABILIZE_METHOD_KEY};
use sq_core_model::{AnimatedProperty, ClipEffect};
use sq_core_time::Id;
use sq_render::program::{GyroMaps, GyroReadiness, WarpMap};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Fake {
    ready: Mutex<bool>,
    prepared: AtomicUsize,
    /// The largest `limit` any readiness ask carried (the render loop never waits inside the engine).
    longest_limit: Mutex<Duration>,
    observers: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

impl GyroMaps for Fake {
    fn prepare(&self, _: &str, _: &GyroflowOptions) {
        self.prepared.fetch_add(1, Ordering::SeqCst);
    }
    fn readiness(&self, _: &str, _: &GyroflowOptions, limit: Duration) -> GyroReadiness {
        let mut l = self.longest_limit.lock().unwrap();
        *l = (*l).max(limit);
        drop(l);
        if *self.ready.lock().unwrap() { GyroReadiness::Ready } else { GyroReadiness::Loading }
    }
    fn map(&self, _: &str, _: &GyroflowOptions, _: i64, _: bool) -> Option<Arc<WarpMap>> {
        (*self.ready.lock().unwrap()).then(|| Arc::new(WarpMap::identity(2, 2)))
    }
    fn add_observer(&self, f: Arc<dyn Fn() + Send + Sync>) {
        self.observers.lock().unwrap().push(f);
    }
}

#[test]
fn nothing_is_shown_while_gyro_data_loads_and_the_first_frame_shows_once_it_is_ready() {
    let fake = Arc::new(Fake::default());
    let hook = GyroHook { maps: Arc::<Fake>::clone(&fake), wait: false };
    let rig = Rig::new(move |d| d.gyro = Some(hook));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    let mut c = clip(10, id(1), 0, 0, 2);
    let mut e = ClipEffect::new(Id::from_u128(99), STABILIZE_KIND);
    e.parameters.insert(STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(1.0));
    c.effects.push(e);
    rig.handle.set_timeline(timeline(vec![vec![c]]), HashMap::new());
    let seen = Arc::clone(&fake);
    rig.wait("the analysis starts when the timeline arrives", move |_| seen.prepared.load(Ordering::SeqCst) >= 1);
    rig.wait("the gate holds the frame", |e| e.gyro_waiting());
    assert!(rig.handle.latest_shown().is_none(), "no picture is shown before the data is ready");
    *fake.ready.lock().unwrap() = true;
    for f in fake.observers.lock().unwrap().clone() {
        f();
    }
    rig.wait("the frame is composed", |e| !e.gyro_waiting());
    rig.wait("the frame is shown", |e| e.compose_calls() > 1);
    assert!(rig.handle.latest_shown().is_some(), "the first frame shows once the data is ready");
}

pub(super) fn stabilized(n: u128, media: Id, at: i64, dur: i64) -> sq_core_model::Clip {
    let mut c = clip(n, media, 0, at, dur);
    let mut e = ClipEffect::new(Id::from_u128(n + 900), STABILIZE_KIND);
    e.parameters.insert(STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(1.0));
    c.effects.push(e);
    c
}

fn fire(fake: &Fake) {
    for f in fake.observers.lock().unwrap().clone() {
        f();
    }
}

#[test]
fn the_render_loop_never_sleeps_for_the_gate_and_still_takes_commands_while_it_waits() {
    let fake = Arc::new(Fake::default());
    let hook = GyroHook { maps: Arc::<Fake>::clone(&fake), wait: false };
    let rig = Rig::new(move |d| d.gyro = Some(hook));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![stabilized(10, id(1), 0, 2)]]), HashMap::new());
    rig.wait("the gate holds the frame", |e| e.gyro_waiting());
    // A command reaches the loop at once (the loop is not asleep inside the gate), also a Stop-like pause and a seek.
    rig.handle.seek(sq_core_time::Time::seconds(1));
    rig.handle.pause();
    rig.handle.sync();
    assert_eq!(*fake.longest_limit.lock().unwrap(), Duration::ZERO, "the gate looks, it does not wait");
    assert!(rig.handle.query(|e| e.gyro_waiting()).unwrap_or(false), "still holding after the commands");
}

#[test]
fn entering_a_loading_stabilized_clip_mid_play_holds_the_clock_and_the_sound_until_it_is_ready() {
    use sq_audio_out::clock::{ManualClock, PlaybackClock};
    use sq_core_time::Time;
    let fake = Arc::new(Fake::default());
    let hook = GyroHook { maps: Arc::<Fake>::clone(&fake), wait: false };
    let clock = Arc::new(ManualClock::default());
    let c = Arc::clone(&clock);
    let rig = Rig::new(move |d| {
        d.gyro = Some(hook);
        d.clock = c as Arc<dyn PlaybackClock>;
    });
    rig.opener.add("a.mov", 250, Duration::from_millis(1));
    rig.opener.add("b.mov", 250, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov"), (id(2), "b.mov")]);
    rig.handle
        .set_timeline(timeline(vec![vec![clip(10, id(1), 0, 0, 2), stabilized(11, id(2), 2, 4)]]), HashMap::new());
    rig.handle.seek(Time::ZERO);
    rig.handle.sync();
    rig.handle.play(sq_core_edit::playback::PlaybackRate::FORWARD);
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while clock.rate().is_paused() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!clock.rate().is_paused(), "the clip before runs");
    clock.advance(Time::new(55, 25)); // 2.2 s: inside the loading clip
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while !clock.rate().is_paused() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(clock.rate().is_paused(), "clock and sound hold while the data loads");
    let held_at = clock.now();
    clock.advance(Time::new(100, 25)); // wall time passes: the held clock must not move
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(clock.now(), held_at, "A/V stay in sync: nothing advances while held");
    assert!(held_at >= Time::new(50, 25), "held inside the stabilized clip, not before it: {held_at:?}");
    *fake.ready.lock().unwrap() = true;
    fire(&fake);
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while clock.rate().is_paused() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!clock.rate().is_paused(), "the clock runs again once the picture is composed");
    assert!(clock.now() >= held_at, "it resumes at the hold position, not behind it");
}

/// Red on 10cda3036: after 10 s without data the original was shown, and it jumped when the data came.
#[test]
fn a_slow_analysis_never_shows_the_original() {
    let fake = Arc::new(Fake::default());
    let hook = GyroHook { maps: Arc::<Fake>::clone(&fake), wait: false };
    let rig = Rig::new(move |d| d.gyro = Some(hook));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![stabilized(10, id(1), 0, 2)]]), HashMap::new());
    rig.wait("the gate holds the frame", |e| e.gyro_waiting());
    std::thread::sleep(Duration::from_millis(11_000));
    assert!(rig.handle.query(|e| e.gyro_waiting()).unwrap_or(false), "still holding after 11 s");
    assert!(rig.handle.latest_shown().is_none(), "the original was shown");
}

/// Ready at once; a map is there only when it was asked for ahead (`warm`) or computed after a look (`compute`).
#[derive(Default)]
pub(super) struct Maps {
    pub there: Mutex<std::collections::BTreeSet<(String, i64)>>,
    pub late: Mutex<Vec<(String, i64)>>,
    /// A looked-for map arrives (the map thread works).
    pub computes: bool,
    pub observers: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

impl GyroMaps for Maps {
    fn map(&self, path: &str, _: &GyroflowOptions, ts: i64, _: bool) -> Option<Arc<WarpMap>> {
        let key = (path.to_string(), ts);
        if self.there.lock().unwrap().contains(&key) {
            return Some(Arc::new(WarpMap::identity(2, 2)));
        }
        self.late.lock().unwrap().push(key.clone());
        if self.computes {
            self.there.lock().unwrap().insert(key);
        }
        None
    }
    fn warm(&self, path: &str, _: &GyroflowOptions, ts: i64) {
        self.there.lock().unwrap().insert((path.to_string(), ts));
    }
    fn add_observer(&self, f: Arc<dyn Fn() + Send + Sync>) {
        self.observers.lock().unwrap().push(f);
    }
}

fn maps_rig(maps: &Arc<Maps>, clock: &Arc<sq_audio_out::clock::ManualClock>) -> Rig {
    let hook = GyroHook { maps: Arc::<Maps>::clone(maps), wait: false };
    let c = Arc::clone(clock);
    let rig = Rig::new(move |d| {
        d.gyro = Some(hook);
        d.clock = c;
    });
    rig.opener.add("a.mov", 100, Duration::from_millis(1));
    rig.opener.add("b.mov", 100, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov"), (id(2), "b.mov")]);
    rig
}

#[test]
fn a_picture_whose_warp_map_is_missing_is_not_shown_without_it() {
    struct Never;
    impl GyroMaps for Never {
        fn map(&self, _: &str, _: &GyroflowOptions, _: i64, _: bool) -> Option<Arc<WarpMap>> {
            None
        }
        fn add_observer(&self, _: Arc<dyn Fn() + Send + Sync>) {}
    }
    let rig = Rig::new(move |d| d.gyro = Some(GyroHook { maps: Arc::new(Never), wait: false }));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![stabilized(10, id(1), 0, 2)]]), HashMap::new());
    rig.wait("the picture waits for its map", |e| e.gyro_waiting());
    std::thread::sleep(Duration::from_millis(200));
    assert!(rig.handle.latest_shown().is_none_or(|s| !s.exact), "the original was shown");
}

/// The maps of the next second are there before their frames, across the cut to another file, paused and after a jump.
#[test]
fn the_maps_of_the_next_second_are_computed_ahead_across_a_cut_and_after_a_jump() {
    use sq_audio_out::clock::PlaybackClock;
    use sq_core_time::Time;
    let maps = Arc::new(Maps { computes: true, ..Maps::default() });
    let clock = Arc::new(sq_audio_out::clock::ManualClock::default());
    let rig = maps_rig(&maps, &clock);
    let both = vec![stabilized(10, id(1), 0, 2), stabilized(20, id(2), 2, 2)];
    rig.handle.set_timeline(timeline(vec![both]), HashMap::new());
    let ahead = |path: &'static str, frames: std::ops::Range<i64>| {
        let m = Arc::clone(&maps);
        move || frames.clone().all(|n| m.there.lock().unwrap().contains(&(path.to_string(), n * 40_000)))
    };
    let first = ahead("a.mov", 0..25);
    rig.wait("paused at the start: 25 frames of the first clip", move |_| first());
    rig.handle.seek(Time::new(40, 25));
    let (rest, cut) = (ahead("a.mov", 40..50), ahead("b.mov", 0..15));
    rig.wait("after a jump: up to the cut and past it", move |_| rest() && cut());
    // Played: no frame is looked for before its map is there.
    maps.late.lock().unwrap().clear();
    rig.handle.play(sq_core_edit::playback::PlaybackRate::FORWARD);
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while clock.rate().is_paused() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!clock.rate().is_paused(), "playback runs");
    for _ in 0..25 {
        clock.advance(Time::new(1, 25));
        std::thread::sleep(Duration::from_millis(40));
    }
    let at = rig.handle.query(|e| e.position()).unwrap_or(Time::ZERO);
    assert!(at >= Time::new(60, 25), "played past the cut: {at:?}");
    rig.handle.pause();
    rig.handle.sync();
    let late = maps.late.lock().unwrap().clone();
    assert!(late.is_empty(), "frames waited for their map: {late:?}");
}
