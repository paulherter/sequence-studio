// SPDX-License-Identifier: GPL-3.0-or-later
//! Which stabilized source frames the next second shows: planned once per sequence frame, a few per loop pass, and asked
//! for again while they stay ahead (the engine drops asks nobody repeats after a jump).

use sq_core_masks::GyroflowOptions;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// (file, options, frame time in the file).
pub type Ask = (String, GyroflowOptions, i64);

/// The look-ahead in seconds of real time, and its largest frame count (the engine's map cache holds a few more).
const AHEAD_SECONDS: f64 = 1.0;
const MAX_FRAMES: i64 = 48;
/// Sequence frames planned per loop pass (one layer plan each): while playing a pass is 2 ms.
const PER_PASS_PLAYING: usize = 2;
const PER_PASS_PAUSED: usize = 8;
/// A frame whose file was not open yet is planned again after this, and everything ahead is asked for again.
const AGAIN: Duration = Duration::from_millis(100);

struct Planned {
    asks: Vec<Ask>,
    /// Not complete: plan it again then.
    again: Option<Instant>,
}

#[derive(Default)]
pub struct GyroAhead {
    active: bool,
    paused: bool,
    frames: HashMap<i64, Planned>,
    asked: Option<Instant>,
}

/// How many sequence frames `AHEAD_SECONDS` of playback at `speed` covers.
pub fn frames_ahead(fps: f64, speed: f64) -> i64 {
    ((fps * speed.abs() * AHEAD_SECONDS).ceil() as i64).clamp(1, MAX_FRAMES)
}

impl GyroAhead {
    /// The sequence or its media changed: nothing planned holds any more.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.asked = None;
    }

    /// Off without stabilized clips (nothing is planned then) and for exports.
    pub fn set_active(&mut self, on: bool) {
        self.active = on;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The next of `frames` (nearest first) that need a plan now; what is no longer ahead is forgotten. A change between
    /// paused and playing plans anew (other pictures may be read, from the proxy).
    pub fn unplanned(&mut self, frames: &[i64], paused: bool, now: Instant) -> Vec<i64> {
        if self.paused != paused {
            self.paused = paused;
            self.clear();
        }
        self.frames.retain(|f, _| frames.contains(f));
        let open = |f: &&i64| self.frames.get(f).is_none_or(|p| p.again.is_some_and(|t| now >= t));
        let limit = if paused { PER_PASS_PAUSED } else { PER_PASS_PLAYING };
        let mut next: Vec<i64> = frames.iter().filter(open).copied().collect();
        next.truncate(limit);
        next
    }

    /// The asks of `frame` (`None`: a file of it is not open yet).
    pub fn plan(&mut self, frame: i64, asks: Option<Vec<Ask>>, now: Instant) {
        let again = asks.is_none().then(|| now + AGAIN);
        if asks.as_ref().is_some_and(|a| !a.is_empty()) {
            self.asked = None; // tell the engine at once
        }
        self.frames.insert(frame, Planned { asks: asks.unwrap_or_default(), again });
    }

    /// Everything planned, nearest frame first, when it is time to ask for it (again); otherwise nothing.
    pub fn due(&mut self, frames: &[i64], now: Instant) -> Vec<&Ask> {
        if self.asked.is_some_and(|t| now.duration_since(t) < AGAIN) {
            return Vec::new();
        }
        self.asked = Some(now);
        frames.iter().filter_map(|f| self.frames.get(f)).flat_map(|p| &p.asks).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(ts: i64) -> Ask {
        ("/a".into(), GyroflowOptions::default(), ts)
    }

    #[test]
    fn a_second_is_covered_at_every_speed_up_to_the_limit() {
        assert_eq!(frames_ahead(25.0, 1.0), 25);
        assert_eq!(frames_ahead(29.97, -1.0), 30);
        assert_eq!(frames_ahead(25.0, 0.5), 13);
        assert_eq!(frames_ahead(60.0, 4.0), MAX_FRAMES);
    }

    #[test]
    fn frames_are_planned_once_nearest_first_and_asked_for_again_while_ahead() {
        let mut a = GyroAhead::default();
        let now = Instant::now();
        let frames: Vec<i64> = (0..5).collect();
        assert_eq!(a.unplanned(&frames, false, now), vec![0, 1]);
        a.plan(0, Some(vec![ask(0)]), now);
        a.plan(1, None, now); // not open yet
        assert_eq!(a.unplanned(&frames, false, now), vec![2, 3], "an unopened file does not block the next frames");
        assert_eq!(a.due(&frames, now).len(), 1);
        assert!(a.due(&frames, now).is_empty(), "not in every pass");
        let later = now + AGAIN;
        assert_eq!(a.due(&frames, later).len(), 1);
        assert_eq!(a.unplanned(&frames, false, later), vec![1, 2]);
        a.plan(2, Some(vec![ask(2)]), later);
        assert_eq!(a.due(&frames, later).len(), 2, "a new frame is asked for at once");
        // A jump forgets, a Play plans anew.
        assert_eq!(a.unplanned(&[2, 9], false, later), vec![9]);
        assert_eq!(a.unplanned(&[2, 9], true, later), vec![2, 9]);
    }
}
