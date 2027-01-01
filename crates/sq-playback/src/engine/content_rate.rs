// SPDX-License-Identifier: GPL-3.0-or-later
//! The display rate playback asks for. While playing the display should refresh (or at least call the window back) at the
//! rate the picture changes at: sequence fps x |speed|. A 25/30 fps sequence then gets one present per frame on an even
//! cadence instead of one per panel refresh, where every window turn longer than a refresh shifts a frame by one refresh
//! (holds of 3 and 5 at 120 Hz). Paused, scrubbing or faster than any panel: the interactive range.
//!
//! The decision is shared and pure. The platform does the asking: the Mac sets a display link's frame rate range and
//! presents on its ticks. shortcut: Windows and Linux ignore the request; map it to a VRR hint / a present interval there.

use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;

/// A frame rate range in Hz, as the system's display links take it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateRange {
    pub minimum: f32,
    pub maximum: f32,
    pub preferred: f32,
}

/// The range of a window that is not playing: as fast as the panel goes.
pub const INTERACTIVE: RateRange = RateRange { minimum: 60.0, maximum: 120.0, preferred: 120.0 };

/// The fastest picture rate a display is asked for.
const FASTEST: f64 = 120.0;

/// What the window asks its display for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DisplayRate {
    /// Not playing (or the picture changes faster than a panel shows): the window draws at the panel's rate.
    Interactive,
    /// Playing: the picture changes `preferred` times a second.
    Content(RateRange),
}

impl DisplayRate {
    pub fn range(self) -> RateRange {
        match self {
            DisplayRate::Interactive => INTERACTIVE,
            DisplayRate::Content(r) => r,
        }
    }

    /// Microseconds between two pictures while playing.
    pub fn content_interval_us(self) -> Option<i64> {
        match self {
            DisplayRate::Interactive => None,
            DisplayRate::Content(r) => Some((1_000_000.0 / f64::from(r.preferred)) as i64),
        }
    }
}

/// The rate to ask the display for: frames last `frame_duration`, the engine plays at `rate`.
pub fn display_rate(frame_duration: Time, rate: PlaybackRate, scrubbing: bool) -> DisplayRate {
    if rate.is_paused() || scrubbing || frame_duration <= Time::ZERO {
        return DisplayRate::Interactive;
    }
    let fps = frame_duration.timescale() as f64 / frame_duration.value() as f64;
    // Slow motion repeats frames: the sequence rate stays.
    let speed = (f64::from(rate.num()).abs() / f64::from(rate.den()).abs().max(1.0)).max(1.0);
    let picture = (fps * speed).max(1.0);
    if picture > FASTEST {
        return DisplayRate::Interactive;
    }
    let f = picture as f32;
    // Up to 30 fps the system may take the exact double (a 60 Hz panel shows 30 fps as 2:2, never 2:3).
    DisplayRate::Content(RateRange { minimum: f, maximum: if picture <= 30.0 { f * 2.0 } else { f }, preferred: f })
}

/// The interval the link really runs at, from a measured one: the content interval or a whole part of it (the system may
/// pick a multiple of the asked rate). A longer measurement is a skipped tick, not a slower link.
pub fn link_interval_us(content_us: i64, measured_us: i64) -> i64 {
    if content_us <= 0 || measured_us <= 0 {
        return content_us.max(1);
    }
    let parts = ((content_us as f64 / measured_us as f64).round() as i64).clamp(1, 8);
    content_us / parts
}
