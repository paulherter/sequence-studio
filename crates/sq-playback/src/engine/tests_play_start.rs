// SPDX-License-Identifier: GPL-3.0-or-later
//! Play in a window that presents at the content rate (Mac): from the first new picture on, every frame is on the glass
//! once, in order. The test plays the window: a 100 Hz display link, one present per picture for a named glass time, and
//! the picture of that slot from the engine's queue. Measured before: the first two frames after every Play never showed.

use super::display_pacing::{DisplayTiming, PresentSlots};
use super::testkit::*;
use sq_audio_out::clock::{HostClock, PlaybackClock};
use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Four refreshes per picture of the 25 fps timeline (as 30 fps on 120 Hz).
const REFRESH_US: i64 = 10_000;
const REFRESHES_BEFORE_PLAY: usize = 6;

/// Plays from `from` for `presents` pictures and returns the frame each present showed.
fn presents(from: i64, rate: PlaybackRate, presents: usize) -> Vec<i64> {
    presents_then(from, rate, presents, |_, _, _| {})
}

/// `presents`, then `after(engine, frame duration, frame in the window)` while it still plays.
fn presents_then(
    from: i64,
    rate: PlaybackRate,
    presents: usize,
    after: impl FnOnce(&Rig, sq_core_time::Time, i64),
) -> Vec<i64> {
    presents_on(None, from, rate, presents, after)
}

/// `presents_then` on a master clock of the test's own.
fn presents_on(
    clock: Option<Arc<dyn PlaybackClock>>,
    from: i64,
    rate: PlaybackRate,
    presents: usize,
    after: impl FnOnce(&Rig, sq_core_time::Time, i64),
) -> Vec<i64> {
    let timing = Arc::new(DisplayTiming::default());
    let shared = Arc::clone(&timing);
    let rig = Rig::new(move |d| {
        d.display = Some(shared);
        if let Some(c) = clock {
            d.clock = c;
        }
    });
    rig.opener.add("a.mov", 250, Duration::ZERO);
    rig.media(&[(id(100), "a.mov")]);
    let t = timeline(vec![vec![clip(10, id(100), 0, 0, 8)]]);
    let fd = t.frame_duration();
    let content_us = fd.value() * 1_000_000 / fd.timescale();
    rig.handle.set_timeline(t, HashMap::new());
    let start = fd * from;
    rig.handle.seek(start);
    rig.wait("the first frame", move |e| e.position() == start && e.is_frame_settled());

    let (mut slots, mut shown, mut seq) = (PresentSlots::default(), Vec::new(), 0);
    let began = Instant::now();
    let (mut refresh, mut last_draw) = (0i64, i64::MIN);
    // The link ticks while the window rests; the first refresh with the engine playing is the first one that draws.
    for _ in 0..REFRESHES_BEFORE_PLAY {
        refresh += 1;
        let at = began + Duration::from_micros((refresh * REFRESH_US) as u64);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        let refresh_time = Duration::from_micros(REFRESH_US as u64);
        timing.link_tick(at, at + refresh_time, refresh_time);
    }
    rig.handle.play(rate);
    while shown.len() < presents {
        assert!(began.elapsed() < Duration::from_secs(10), "playback stopped: {shown:?}");
        refresh += 1;
        let at = began + Duration::from_micros((refresh * REFRESH_US) as u64);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        let glass = at + Duration::from_micros(REFRESH_US as u64);
        timing.link_tick(at, glass, Duration::from_micros(REFRESH_US as u64));
        let glass_us = timing.micros(glass);
        if last_draw != i64::MIN && glass_us - last_draw < content_us - REFRESH_US / 2 {
            continue;
        }
        last_draw = glass_us;
        // One picture interval after this refresh's vsync, as `content_pacing::display_refresh` names it.
        let target = glass_us - REFRESH_US + content_us;
        timing.set_next_slot(Some((target, content_us)));
        let picture = rig.handle.shown_for_slot(timing.next_slot()).or_else(|| rig.handle.latest_shown());
        shown.push(picture.expect("a picture").position.frame_index(fd));
        let tick = slots.presented_on_link(seq, target, content_us);
        seq += 1;
        timing.set_next_slot(Some((target + content_us, content_us)));
        timing.slot_tick(tick);
    }
    after(&rig, fd, *shown.last().expect("a present"));
    shown
}

/// The presents from the last one of the start picture on.
fn moving(shown: &[i64], from: i64) -> Vec<i64> {
    let still = shown.iter().take_while(|f| **f == from).count();
    assert!((1..=12).contains(&still), "the start picture stood for {still} presents: {shown:?}");
    shown[still - 1..].to_vec()
}

#[test]
fn every_frame_after_play_reaches_the_glass_in_order() {
    for from in [0, 37, 125] {
        let m = moving(&presents(from, PlaybackRate::FORWARD, 40), from);
        let want: Vec<i64> = (0..m.len() as i64).map(|n| from + n).collect();
        assert_eq!(m, want, "play from frame {from}");
    }
}

/// An audio output: the position stands for `delay` after a start (the first block is not heard yet), then it runs.
struct LateClock {
    host: HostClock,
    delay: Duration,
    started: Mutex<Option<(Instant, Time, PlaybackRate)>>,
}

impl PlaybackClock for LateClock {
    fn now(&self) -> Time {
        let mut started = self.started.lock().unwrap();
        if let Some((at, position, rate)) = *started {
            if at.elapsed() < self.delay {
                return position;
            }
            self.host.start(position, rate);
            *started = None;
        }
        self.host.now()
    }
    fn rate(&self) -> PlaybackRate {
        self.started.lock().unwrap().map_or_else(|| self.host.rate(), |s| s.2)
    }
    fn start(&self, position: Time, rate: PlaybackRate) {
        *self.started.lock().unwrap() = Some((Instant::now(), position, rate));
    }
    fn stop(&self) -> Time {
        let at = self.now();
        *self.started.lock().unwrap() = None;
        self.host.stop();
        at
    }
    fn set_rate(&self, rate: PlaybackRate) {
        self.start(self.now(), rate);
    }
    fn seek(&self, position: Time) {
        self.start(position, self.rate());
    }
    fn start_delay(&self) -> Duration {
        self.delay
    }
}

/// With a sound device the clock moves only when the first sound is heard. Laid out for a clock that runs at once, the
/// first pictures stood twice as long and the ones after them never showed.
#[test]
fn every_frame_after_play_shows_once_when_the_sound_starts_late() {
    for (from, delay) in [(0, 30), (37, 70), (125, 130)] {
        let clock = Arc::new(LateClock {
            host: HostClock::new(),
            delay: Duration::from_millis(delay),
            started: Mutex::new(None),
        });
        let m = moving(&presents_on(Some(clock), from, PlaybackRate::FORWARD, 40, |_, _, _| {}), from);
        let want: Vec<i64> = (0..m.len() as i64).map(|n| from + n).collect();
        assert_eq!(m, want, "play from frame {from}, the sound {delay} ms late");
    }
}

#[test]
fn double_speed_and_reverse_start_on_an_even_step() {
    let m = moving(&presents(10, PlaybackRate::new(2, 1), 30), 10);
    assert!((1..=2).contains(&(m[1] - m[0])), "{m:?}");
    assert!(m[1..].windows(2).all(|w| w[1] - w[0] == 2), "{m:?}");
    let m = moving(&presents(100, PlaybackRate::REVERSE, 30), 100);
    assert!(m.windows(2).all(|w| w[0] - w[1] == 1), "{m:?}");
}

/// The window took nothing for `missed` pictures before the Pause (a busy moment): the older picture is still on screen.
#[test]
fn pause_and_a_step_start_from_the_picture_in_the_window() {
    let at = |rig: &Rig, fd| rig.handle.query(|e| e.position()).expect("the engine answers").frame_index(fd);
    for (rate, missed) in [
        (PlaybackRate::FORWARD, 0),
        (PlaybackRate::FORWARD, 5),
        (PlaybackRate::new(2, 1), 0),
        (PlaybackRate::REVERSE, 0),
    ] {
        let wait = std::time::Duration::from_millis(40 * missed);
        presents_then(100, rate, 20, |rig, fd, seen| {
            std::thread::sleep(wait);
            rig.handle.pause();
            assert_eq!(at(rig, fd), seen, "the picture jumped at Pause, {rate:?}, {missed} missed");
            // The picture that comes now is that one, exact, and the sound's clock stands.
            rig.wait("the paused picture", |e| e.is_frame_settled());
            let shown = rig.handle.latest_shown().expect("a picture");
            assert_eq!(shown.position.frame_index(fd), seen, "{rate:?}");
            assert!(rig.handle.status().rate.is_none_or(PlaybackRate::is_paused));
        });
        presents_then(100, rate, 20, |rig, fd, seen| {
            std::thread::sleep(wait);
            rig.handle.step(1);
            assert_eq!(at(rig, fd), seen + 1, "one frame on from the picture on screen, {rate:?}");
        });
    }
}
