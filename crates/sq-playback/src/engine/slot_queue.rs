// SPDX-License-Identifier: GPL-3.0-or-later
//! A small queue of composed frames, each tagged with the display slot (the glass time) it was composed for. The engine
//! composes ahead into it; the window presents the frame of THIS slot, not the newest one. Pure and platform-free: the
//! platforms only feed present and vsync times.

use std::collections::VecDeque;

/// How many slots ahead of the next present the engine picks frames for (the compose deadline grows by one present
/// turn per slot).
pub const AHEAD_SLOTS: i64 = 2;
/// The engine thread wakes when the window reports a new slot, not only on its poll.
pub const WAKE_ON_SLOT: bool = true;

/// Composed frames by slot, oldest first.
pub struct SlotQueue<T> {
    frames: VecDeque<(i64, T)>,
}

impl<T> Default for SlotQueue<T> {
    fn default() -> SlotQueue<T> {
        SlotQueue { frames: VecDeque::new() }
    }
}

/// More frames than this are never kept (the compositor's output ring is 4 textures).
const CAPACITY: usize = 4;

impl<T: Clone> SlotQueue<T> {
    /// The engine composed `frame` for the glass time `slot_us`. Frames stay in slot order; a frame for a slot that already
    /// has one replaces it.
    pub fn push(&mut self, slot_us: i64, frame: T) {
        while self.frames.back().is_some_and(|(s, _)| *s >= slot_us) {
            self.frames.pop_back();
        }
        self.frames.push_back((slot_us, frame));
        while self.frames.len() > CAPACITY {
            self.frames.pop_front();
        }
    }

    /// The frame for the present whose slot is `slot_us`: the newest one composed for that slot or an earlier one (the frame
    /// on the glass stays until the slot of the next arrives); frames composed for later slots wait. Older frames are dropped.
    /// When every frame is for a later slot (the window starts mid-queue), the earliest of them.
    pub fn take_for(&mut self, slot_us: i64, interval_us: i64) -> Option<T> {
        let due = slot_us.saturating_add(interval_us / 2);
        let n = self.frames.iter().take_while(|(s, _)| *s <= due).count();
        if n == 0 {
            return self.frames.front().map(|(_, f)| f.clone()); // guard-ok: production code, the earliest later frame is the answer when every frame is for a later slot (test with_only_later_frames_...)
        }
        self.frames.drain(..n - 1);
        self.frames.front().map(|(_, f)| f.clone())
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_waits_for_its_slot_and_the_older_one_holds_until_then() {
        let mut q = SlotQueue::default();
        q.push(100, 'a');
        q.push(400, 'b');
        assert_eq!(q.take_for(100, 100), Some('a'));
        assert_eq!(q.take_for(200, 100), Some('a'));
        assert_eq!(q.take_for(300, 100), Some('a'));
        assert_eq!(q.take_for(400, 100), Some('b'));
        assert_eq!(q.len(), 1, "the older frame is dropped once its successor is due");
    }

    #[test]
    fn with_only_later_frames_the_earliest_shows_and_nothing_is_dropped() {
        let mut q = SlotQueue::default();
        q.push(500, 'x');
        q.push(900, 'y');
        assert_eq!(q.take_for(100, 100), Some('x'));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn capacity_is_bounded() {
        let mut q = SlotQueue::default();
        for i in 0..10 {
            q.push(i * 100, i);
        }
        assert_eq!(q.len(), CAPACITY);
    }
}
