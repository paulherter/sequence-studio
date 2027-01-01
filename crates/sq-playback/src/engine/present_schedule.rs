// SPDX-License-Identifier: GPL-3.0-or-later
//! Present scheduling, pure and platform-free. The window makes each present for a glass slot (`PresentSlots`). The system
//! shows a present at the first vsync it is ready for, which depends on the GPU and the compositor and is not always the
//! slot (B3: most long holds are presents that reached the glass on another refresh than predicted). So each present is
//! handed to the system with a "not before" time half a refresh ahead of its slot: the system then shows it at the vsync of
//! its slot, however early it was made, and a late turn does not move it. The phase of the real vsync grid against the
//! model's grid is learned from the glass times the platform reports (Mac `presentedTime`; Linux `wp_presentation` and
//! Windows DXGI frame statistics feed the same `glass_seen`). Platforms only apply the time (Mac: `presentDrawable:atTime:`).

use std::collections::VecDeque;

/// Presents remembered until their glass time arrives (reports come a few presents late).
const PENDING: usize = 32;
/// The share of the phase error taken per report (1 / this).
const PHASE_GAIN: i64 = 4;

/// Decides the earliest time the system may show each present, and follows the real vsync phase.
#[derive(Default)]
pub struct PresentSchedule {
    /// (present sequence number, slot it was made for), oldest first.
    pending: VecDeque<(u64, i64)>,
    /// How far the real vsync grid lies after the model's (us, within half a refresh either way).
    phase_us: i64,
}

impl PresentSchedule {
    /// The earliest time (us, the timing's epoch) the system may show a present made for the glass time `target_us`: half a
    /// refresh before the slot's vsync, moved by the learned phase. `None`: no slot known, present at once.
    pub fn not_before_us(&self, target_us: Option<i64>, interval_us: i64) -> Option<i64> {
        let target = target_us?;
        (interval_us > 0).then(|| target + self.phase_us - interval_us / 2)
    }

    /// Present `seq` was made for `target_us` (`None`: no slot known).
    pub fn scheduled(&mut self, seq: u64, target_us: Option<i64>) {
        let Some(t) = target_us else { return }; // guard-ok: production code, no slot known means nothing to remember
        if self.pending.len() >= PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, t));
    }

    /// The display showed present `seq` at `glass_us`. The distance to its slot, taken modulo a refresh, is the grid's phase
    /// error: whole refreshes are the slot model's business (`PresentSlots::glass_seen`), the fraction is learned here.
    pub fn glass_seen(&mut self, seq: u64, glass_us: i64, interval_us: i64) {
        let Some(i) = self.pending.iter().position(|(s, _)| *s == seq) else { return }; // guard-ok: production code, a report for an unknown present is ignored (test an_unknown_sequence_is_ignored)
        let target = self.pending[i].1;
        self.pending.drain(..=i);
        if interval_us <= 0 {
            return; // guard-ok: production code, no phase can be computed without a refresh interval
        }
        let half = interval_us / 2;
        let wrapped = (glass_us - target - self.phase_us + half).rem_euclid(interval_us) - half;
        let moved = self.phase_us + wrapped / PHASE_GAIN;
        // The phase is a point on the circle of one refresh: it wraps, it is not clamped (the display link and the glass clock can differ by any fraction).
        self.phase_us = (moved + half).rem_euclid(interval_us) - half;
    }

    /// The learned phase (us), for the logs.
    pub fn phase_us(&self) -> i64 {
        self.phase_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_present_is_held_until_half_a_refresh_before_its_slot() {
        let s = PresentSchedule::default();
        assert_eq!(s.not_before_us(Some(100_000), 8_000), Some(96_000));
        assert_eq!(s.not_before_us(None, 8_000), None);
    }

    #[test]
    fn a_grid_that_runs_late_moves_the_time_and_settles() {
        let mut s = PresentSchedule::default();
        for seq in 0..40u64 {
            let target = 100_000 + seq as i64 * 8_000;
            s.scheduled(seq, Some(target));
            s.glass_seen(seq, target + 1_500, 8_000);
        }
        assert!((s.phase_us() - 1_500).abs() < 100, "phase {}", s.phase_us());
    }

    #[test]
    fn whole_refreshes_of_error_are_not_phase() {
        let mut s = PresentSchedule::default();
        for seq in 0..20u64 {
            let target = seq as i64 * 8_000;
            s.scheduled(seq, Some(target));
            s.glass_seen(seq, target + 8_000, 8_000);
        }
        assert_eq!(s.phase_us(), 0);
    }

    #[test]
    fn an_unknown_sequence_is_ignored() {
        let mut s = PresentSchedule::default();
        s.glass_seen(7, 123, 8_000);
        assert_eq!(s.phase_us(), 0);
    }
}
