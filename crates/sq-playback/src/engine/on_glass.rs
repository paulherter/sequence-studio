// SPDX-License-Identifier: GPL-3.0-or-later
//! On-glass playback counters. `LateFrames` counts what the engine published; this counts what reached the display: the
//! platform reports a glass time per present (Mac `presentedTime`; Wayland presentation-time and DXGI frame statistics
//! feed the same two calls), and the meter pairs it with the picture that present showed.

use std::collections::BTreeMap;

/// What the glass showed so far in one play run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlassCounts {
    /// Distinct pictures that reached the glass.
    pub pictures: u64,
    /// Pictures that stayed on the glass longer than 1.5 frames before the next one came (a held or late frame).
    pub late: u64,
    /// Refreshes that showed a stand-in picture.
    pub standin_refreshes: u64,
    /// The longest gap between two distinct pictures, ms.
    pub max_gap_ms: f64,
}

/// Presents whose glass time never came are dropped from the pairing after this many newer presents.
const EXPIRE: u64 = 24;
/// A picture on the glass longer than this many frames before the next one is late.
const LATE_FACTOR: f64 = 1.5;

/// Pairs presents (what was shown) with their glass times and counts late frames and stand-ins as the viewer saw them.
/// Presents are judged in sequence order, so glass times may arrive late and out of order.
#[derive(Debug, Default)]
pub struct GlassMeter {
    frame_ms: f64,
    shown: BTreeMap<u64, (i64, bool)>,
    glass: BTreeMap<u64, f64>,
    /// The next present sequence number to judge, once one was seen.
    next: Option<u64>,
    newest: u64,
    /// The newest distinct picture: its frame and the glass time it first appeared.
    picture: Option<(i64, f64)>,
    counts: GlassCounts,
}

impl GlassMeter {
    /// A new play run: frames last `frame_ms`.
    pub fn start(&mut self, frame_ms: f64) {
        *self = GlassMeter { frame_ms, ..GlassMeter::default() };
    }

    /// Present `seq` showed timeline frame `frame` (`standin`: drawn from an older picture of some layer).
    pub fn present(&mut self, seq: u64, frame: i64, standin: bool) {
        self.next.get_or_insert(seq);
        self.newest = self.newest.max(seq);
        self.shown.insert(seq, (frame, standin));
        self.settle();
    }

    /// Present `seq` reached the glass at `glass_ms`.
    pub fn glass(&mut self, seq: u64, glass_ms: f64) {
        self.glass.insert(seq, glass_ms);
        self.settle();
    }

    /// The counts of everything that has a glass time.
    pub fn counts(&self) -> GlassCounts {
        self.counts
    }

    fn settle(&mut self) {
        while let Some(seq) = self.next {
            let Some(&(frame, standin)) = self.shown.get(&seq) else { break };
            let Some(&at) = self.glass.get(&seq) else {
                if self.newest < seq + EXPIRE {
                    break;
                }
                // No glass time ever came for this present: it is not judged.
                self.shown.remove(&seq);
                self.next = Some(seq + 1);
                continue;
            };
            self.shown.remove(&seq);
            self.glass.remove(&seq);
            self.next = Some(seq + 1);
            self.judge(frame, standin, at);
        }
    }

    fn judge(&mut self, frame: i64, standin: bool, at: f64) {
        if standin {
            self.counts.standin_refreshes += 1;
        }
        match self.picture {
            Some((f, _)) if f == frame => {}
            previous => {
                if let Some((_, since)) = previous {
                    let gap = at - since;
                    self.counts.max_gap_ms = self.counts.max_gap_ms.max(gap);
                    if self.frame_ms > 0.0 && gap > self.frame_ms * LATE_FACTOR {
                        self.counts.late += 1;
                    }
                }
                self.counts.pictures += 1;
                self.picture = Some((frame, at));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::late_frames::LateFrames;

    /// 30 fps on a 120 Hz glass: each frame 4 refreshes of 8.333 ms. Frame 5 comes 3 refreshes late (7 refreshes held
    /// for frame 4), the engine still published every frame as exact.
    fn run(meter: &mut GlassMeter, late_at: i64, standin_at: Option<i64>) {
        let (fd, refresh) = (1000.0 / 30.0, 1000.0 / 120.0);
        meter.start(fd);
        let mut seq = 0;
        let mut t = 0.0;
        for frame in 0..12 {
            let hold = if frame == late_at - 1 { 7 } else { 4 };
            for _ in 0..hold {
                meter.present(seq, frame, standin_at == Some(frame));
                // glass times arrive a few presents after the present call
                meter.glass(seq, t);
                seq += 1;
                t += refresh;
            }
        }
    }

    #[test]
    fn a_frame_held_three_refreshes_too_long_counts_late_on_the_glass() {
        // What the old counter sees: every published frame exact, so nothing late.
        let mut published = LateFrames::default();
        published.start(0);
        for f in 1..12 {
            published.shown(f, true, 0, false);
        }
        assert_eq!(published.late(), 0, "the published-frame counter is blind to a held frame");

        let mut m = GlassMeter::default();
        run(&mut m, 5, None);
        let c = m.counts();
        assert_eq!(c.late, 1, "{c:?}");
        assert!((c.max_gap_ms - 7.0 * 1000.0 / 120.0).abs() < 0.01, "{c:?}");
    }

    #[test]
    fn an_even_cadence_has_no_late_frames_and_stand_in_refreshes_are_counted() {
        let mut m = GlassMeter::default();
        run(&mut m, 99, Some(3));
        let c = m.counts();
        assert_eq!((c.late, c.standin_refreshes), (0, 4), "{c:?}");
    }

    #[test]
    fn glass_times_arriving_late_and_out_of_order_give_the_same_counts() {
        let (fd, refresh) = (1000.0 / 30.0, 1000.0 / 120.0);
        let mut m = GlassMeter::default();
        m.start(fd);
        for seq in 0..12 {
            m.present(seq, (seq / 4) as i64, false);
        }
        for seq in [3, 1, 0, 2, 7, 5, 4, 6, 8, 9, 10, 11] {
            m.glass(seq, seq as f64 * refresh);
        }
        assert_eq!((m.counts().late, m.counts().pictures), (0, 3));
    }
}
