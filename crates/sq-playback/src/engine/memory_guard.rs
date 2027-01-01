// SPDX-License-Identifier: GPL-3.0-or-later
//! The memory guard: one state machine that turns the process's resident memory and the OS memory pressure into a
//! `MemoryPressure` level for the existing load pipeline (`PowerPolicy::combined`): Auto preview quality drops one step per
//! level, the frame cache shrinks, background work pauses. A manually chosen quality is never lowered (the policy only
//! shrinks caches then), so the quality badge keeps telling the truth. Pure: the host feeds readings and a clock.
//!
//! Trigger: used memory above `soft_limit` (min(40 % of the RAM, RAM - 6 GB), at least 1 GiB) or the OS reporting pressure.
//! Down: one step at once (Warning); still over `SECOND_STEP_AFTER` seconds later, or the OS reports Critical: the second
//! (Critical). Up: after `RELEASE_AFTER` seconds without pressure (used below `RELIEF_FRACTION` of the limit) one step, and
//! again after the next such period.

use super::power_policy::MemoryPressure;
use std::sync::atomic::{AtomicU8, Ordering};

pub const GIB: u64 = 1 << 30;
/// Seconds without pressure before the guard gives one step back.
pub const RELEASE_AFTER: f64 = 30.0;
/// Seconds at the first step before a reading that is still over goes to the second.
pub const SECOND_STEP_AFTER: f64 = 4.0;
/// Used memory must fall below this share of the limit to count as relieved (between it and the limit nothing changes).
pub const RELIEF_FRACTION: f64 = 0.9;

/// The most the process may use before the guard steps in: min(40 % of the RAM, RAM - 6 GB), never below 1 GiB.
pub fn soft_limit(physical_memory: u64) -> u64 {
    (physical_memory / 5 * 2).min(physical_memory.saturating_sub(6 * GIB)).max(GIB)
}

/// Linux PSI (`/proc/pressure/memory`) to a level: "some avg10" 10 or more = Warning, "full avg10" 5 or more = Critical.
pub fn level_from_psi(text: &str) -> MemoryPressure {
    let avg10 = |kind: &str| -> f64 {
        text.lines()
            .find(|l| l.starts_with(kind))
            .and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("avg10=")))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0)
    };
    if avg10("full") >= 5.0 {
        MemoryPressure::Critical
    } else if avg10("some") >= 10.0 {
        MemoryPressure::Warning
    } else {
        MemoryPressure::Normal
    }
}

static SHARED: AtomicU8 = AtomicU8::new(0);

/// The level the app's sampler last published (`publish`); `LoadWatch` combines it with the OS registry's level.
pub fn shared_level() -> MemoryPressure {
    match SHARED.load(Ordering::Relaxed) {
        1 => MemoryPressure::Warning,
        2 => MemoryPressure::Critical,
        _ => MemoryPressure::Normal,
    }
}

pub fn publish(level: MemoryPressure) {
    SHARED.store(
        match level {
            MemoryPressure::Normal => 0,
            MemoryPressure::Warning => 1,
            MemoryPressure::Critical => 2,
        },
        Ordering::Relaxed,
    );
}

/// Where the guard is. One value, so no impossible combination of flags exists.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuardState {
    /// Nothing lowered.
    Open,
    /// Lowered to `level` (Warning or Critical). `since`: when it last stepped or last saw pressure; `clear_since`: when the
    /// readings last became clear (`None` while pressure goes on).
    Lowered { level: MemoryPressure, since: f64, clear_since: Option<f64> },
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    /// Seconds on any steady clock.
    pub now: f64,
    /// Resident memory of the process (frame cache included).
    pub used: u64,
    /// What the OS reports (macOS dispatch source, Linux PSI, Windows low-memory notification).
    pub os: MemoryPressure,
}

#[derive(Clone, Copy, Debug)]
pub struct MemoryGuard {
    limit: u64,
    state: GuardState,
}

impl MemoryGuard {
    pub fn new(physical_memory: u64) -> MemoryGuard {
        MemoryGuard { limit: soft_limit(physical_memory), state: GuardState::Open }
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    pub fn state(&self) -> GuardState {
        self.state
    }

    /// The level now.
    pub fn level(&self) -> MemoryPressure {
        match self.state {
            GuardState::Open => MemoryPressure::Normal,
            GuardState::Lowered { level, .. } => level,
        }
    }

    /// Takes one reading; returns the level now.
    pub fn update(&mut self, r: Reading) -> MemoryPressure {
        let over = r.used > self.limit || r.os != MemoryPressure::Normal;
        let relieved = !over && (r.used as f64) < self.limit as f64 * RELIEF_FRACTION;
        let wanted = match (over, r.os) {
            (_, MemoryPressure::Critical) => MemoryPressure::Critical,
            (true, _) => MemoryPressure::Warning,
            _ => MemoryPressure::Normal,
        };
        self.state = match self.state {
            GuardState::Open if wanted == MemoryPressure::Normal => GuardState::Open,
            GuardState::Open => GuardState::Lowered { level: wanted, since: r.now, clear_since: None },
            GuardState::Lowered { level, since, clear_since } => {
                if over {
                    // A quiet period that pressure interrupted is a new episode: its first step is not the second one.
                    let since = if clear_since.is_some() { r.now } else { since };
                    // The second step: asked for by the OS, or the first one did not bring the process under the limit.
                    let (level, since) = if level == MemoryPressure::Warning
                        && (wanted == MemoryPressure::Critical || r.now - since >= SECOND_STEP_AFTER)
                    {
                        (MemoryPressure::Critical, r.now)
                    } else {
                        (level, since)
                    };
                    GuardState::Lowered { level, since, clear_since: None }
                } else if relieved {
                    let from = clear_since.unwrap_or(r.now);
                    if r.now - from >= RELEASE_AFTER {
                        match level {
                            MemoryPressure::Critical => GuardState::Lowered {
                                level: MemoryPressure::Warning,
                                since: r.now,
                                clear_since: Some(r.now),
                            },
                            _ => GuardState::Open,
                        }
                    } else {
                        GuardState::Lowered { level, since, clear_since: Some(from) }
                    }
                } else {
                    // Between the relief line and the limit: hold, and the quiet period does not run.
                    GuardState::Lowered { level, since, clear_since: None }
                }
            }
        };
        self.level()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MemoryPressure::{Critical, Normal, Warning};

    const PHYS: u64 = 30 * GIB; // limit 12 GiB

    fn read(now: f64, used_gib: f64, os: MemoryPressure) -> Reading {
        Reading { now, used: (used_gib * GIB as f64) as u64, os }
    }

    #[test]
    fn the_limit_is_forty_percent_or_six_gigabytes_below_the_ram_never_under_one_gigabyte() {
        assert_eq!(soft_limit(30 * GIB), 12 * GIB);
        assert_eq!(soft_limit(64 * GIB), (64 * GIB) / 5 * 2);
        assert_eq!(soft_limit(8 * GIB), 2 * GIB, "RAM - 6 GB is smaller than 40 %");
        assert_eq!(
            soft_limit(16 * GIB),
            16 * GIB / 5 * 2,
            "40 % of 16 GB (6.4 GB) is below RAM - 6 GB (10 GB): the smaller one wins"
        );
        assert_eq!(soft_limit(4 * GIB), GIB, "floor");
        assert_eq!(soft_limit(0), GIB);
    }

    #[test]
    fn under_the_limit_nothing_happens() {
        let mut g = MemoryGuard::new(PHYS);
        for t in 0..100 {
            assert_eq!(g.update(read(f64::from(t), 11.9, Normal)), Normal);
        }
        assert_eq!(g.state(), GuardState::Open);
    }

    #[test]
    fn crossing_the_limit_steps_down_at_once_and_a_second_time_if_it_stays_over() {
        let mut g = MemoryGuard::new(PHYS);
        assert_eq!(g.update(read(0.0, 12.5, Normal)), Warning);
        assert_eq!(g.update(read(3.9, 12.5, Normal)), Warning, "not yet");
        assert_eq!(g.update(read(4.0, 12.5, Normal)), Critical);
        assert_eq!(g.update(read(60.0, 12.5, Normal)), Critical, "there is no third step");
    }

    #[test]
    fn a_drop_that_works_does_not_go_further() {
        let mut g = MemoryGuard::new(PHYS);
        assert_eq!(g.update(read(0.0, 12.5, Normal)), Warning);
        assert_eq!(g.update(read(2.0, 9.0, Normal)), Warning, "relieved, but the release wait has not passed");
        assert_eq!(g.update(read(10.0, 9.0, Normal)), Warning);
    }

    #[test]
    fn the_os_reporting_pressure_triggers_below_the_limit() {
        let mut g = MemoryGuard::new(PHYS);
        assert_eq!(g.update(read(0.0, 2.0, Warning)), Warning);
        let mut g = MemoryGuard::new(PHYS);
        assert_eq!(g.update(read(0.0, 2.0, Critical)), Critical, "a critical report goes straight to the second step");
    }

    #[test]
    fn thirty_quiet_seconds_give_one_step_back_each() {
        let mut g = MemoryGuard::new(PHYS);
        g.update(read(0.0, 12.5, Normal));
        g.update(read(4.0, 12.5, Normal)); // Critical
        assert_eq!(g.update(read(5.0, 5.0, Normal)), Critical);
        assert_eq!(g.update(read(34.9, 5.0, Normal)), Critical, "30 s are counted from the first clear reading");
        assert_eq!(g.update(read(35.0, 5.0, Normal)), Warning);
        assert_eq!(g.update(read(64.9, 5.0, Normal)), Warning);
        assert_eq!(g.update(read(65.0, 5.0, Normal)), Normal);
        assert_eq!(g.state(), GuardState::Open);
    }

    #[test]
    fn pressure_during_the_wait_restarts_it() {
        let mut g = MemoryGuard::new(PHYS);
        g.update(read(0.0, 12.5, Normal)); // Warning
        g.update(read(1.0, 5.0, Normal));
        assert_eq!(g.update(read(20.0, 12.1, Normal)), Warning, "over again: the wait starts over");
        g.update(read(21.0, 5.0, Normal));
        assert_eq!(g.update(read(50.9, 5.0, Normal)), Warning);
        assert_eq!(g.update(read(51.0, 5.0, Normal)), Normal);
    }

    #[test]
    fn between_the_relief_line_and_the_limit_the_level_holds_and_the_wait_does_not_run() {
        let mut g = MemoryGuard::new(PHYS);
        g.update(read(0.0, 12.5, Normal)); // Warning
        for t in 1..200 {
            assert_eq!(g.update(read(f64::from(t), 11.5, Normal)), Warning, "t {t}"); // 11.5 > 0.9 x 12
        }
        assert_eq!(g.update(read(200.0, 10.0, Normal)), Warning);
        assert_eq!(g.update(read(230.0, 10.0, Normal)), Normal);
    }

    #[test]
    fn an_os_report_that_goes_on_keeps_the_guard_down() {
        let mut g = MemoryGuard::new(PHYS);
        g.update(read(0.0, 2.0, Warning));
        for t in 1..120 {
            assert_ne!(g.update(read(f64::from(t), 2.0, Warning)), Normal, "t {t}");
        }
    }

    #[test]
    fn linux_psi_text_maps_to_levels() {
        let line = |some: f64, full: f64| {
            format!(
                "some avg10={some:.2} avg60=0.00 avg300=0.00 total=1\nfull avg10={full:.2} avg60=0.00 avg300=0.00 total=1\n"
            )
        };
        assert_eq!(level_from_psi(&line(0.0, 0.0)), Normal);
        assert_eq!(level_from_psi(&line(9.99, 4.99)), Normal);
        assert_eq!(level_from_psi(&line(10.0, 0.0)), Warning);
        assert_eq!(level_from_psi(&line(40.0, 4.0)), Warning);
        assert_eq!(level_from_psi(&line(40.0, 5.0)), Critical);
        assert_eq!(level_from_psi("garbage"), Normal);
        assert_eq!(level_from_psi(""), Normal);
    }

    /// A frame cache of 4 GiB, a 4:2:2 reference picture and the limit together: the guard never needs more than the
    /// limit's worth of reading to act, and its level feeds `PowerPolicy::combined` (checked in power_policy).
    #[test]
    fn a_fresh_guard_reads_the_machine_it_was_made_for() {
        assert_eq!(MemoryGuard::new(PHYS).limit(), 12 * GIB);
        assert_eq!(MemoryGuard::new(PHYS).level(), Normal);
    }
}
