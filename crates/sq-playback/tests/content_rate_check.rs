// SPDX-License-Identifier: GPL-3.0-or-later
//! check: T1 content-rate display link. While playing the display is asked for the rate the picture changes at, and the
//! window presents once per link tick for the tick's own target time. 30 fps on a 120 Hz panel must then be on the glass
//! 4,4,4,4 refreshes per frame even when a window turn takes several refreshes. Only synthetic times.

use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use sq_playback::engine::content_rate::{DisplayRate, INTERACTIVE, RateRange, display_rate, link_interval_us};
use sq_playback::engine::display_pacing::{DisplayPacer, DisplayTick, PresentSlots};
use sq_playback::engine::slot_queue::SlotQueue;
use std::collections::BTreeMap;

const FD30: Time = Time::new(1, 30);

fn content(minimum: f32, maximum: f32, preferred: f32) -> DisplayRate {
    DisplayRate::Content(RateRange { minimum, maximum, preferred })
}

#[test]
fn playing_asks_for_the_sequence_rate_and_may_take_its_double_up_to_30_fps() {
    assert_eq!(display_rate(FD30, PlaybackRate::FORWARD, false), content(30.0, 60.0, 30.0));
    assert_eq!(display_rate(Time::new(1, 25), PlaybackRate::FORWARD, false), content(25.0, 50.0, 25.0));
    assert_eq!(display_rate(Time::new(1, 24), PlaybackRate::REVERSE, false), content(24.0, 48.0, 24.0));
    assert_eq!(display_rate(Time::new(1, 60), PlaybackRate::FORWARD, false), content(60.0, 60.0, 60.0));
    assert_eq!(display_rate(Time::new(1, 50), PlaybackRate::FORWARD, false), content(50.0, 50.0, 50.0));
}

#[test]
fn paused_scrubbing_or_too_fast_keeps_the_interactive_range() {
    assert_eq!(display_rate(FD30, PlaybackRate::ZERO, false), DisplayRate::Interactive);
    assert_eq!(display_rate(FD30, PlaybackRate::FORWARD, true), DisplayRate::Interactive);
    assert_eq!(display_rate(Time::new(0, 1), PlaybackRate::FORWARD, false), DisplayRate::Interactive);
    // 60 fps at 4x changes the picture 240 times a second: more than any panel shows.
    assert_eq!(display_rate(Time::new(1, 60), PlaybackRate::whole(4), false), DisplayRate::Interactive);
    assert_eq!(DisplayRate::Interactive.range(), INTERACTIVE);
    assert_eq!(INTERACTIVE, RateRange { minimum: 60.0, maximum: 120.0, preferred: 120.0 });
}

#[test]
fn speed_scales_the_rate_but_slow_motion_keeps_the_sequence_rate() {
    assert_eq!(display_rate(FD30, PlaybackRate::whole(2), false), content(60.0, 60.0, 60.0));
    assert_eq!(display_rate(FD30, PlaybackRate::whole(-2), false), content(60.0, 60.0, 60.0));
    assert_eq!(display_rate(FD30, PlaybackRate::new(1, 2), false), content(30.0, 60.0, 30.0));
    assert_eq!(display_rate(FD30, PlaybackRate::FORWARD, false).content_interval_us(), Some(33_333));
    assert_eq!(DisplayRate::Interactive.content_interval_us(), None);
}

#[test]
fn the_link_interval_is_the_content_interval_or_a_whole_part_of_it() {
    // The system may run the link at the content rate or at a whole multiple of it; measured intervals carry jitter.
    assert_eq!(link_interval_us(33_333, 33_290), 33_333);
    assert_eq!(link_interval_us(33_333, 33_410), 33_333);
    assert_eq!(link_interval_us(33_333, 16_700), 16_666);
    assert_eq!(link_interval_us(33_333, 8_300), 8_333);
    assert_eq!(link_interval_us(40_000, 20_050), 20_000);
    // A skipped tick or nonsense is not a slower link.
    assert_eq!(link_interval_us(33_333, 66_700), 33_333);
    assert_eq!(link_interval_us(33_333, 0), 33_333);
}

fn micros(us: i64) -> Time {
    Time::new(us, 1_000_000)
}

/// Refreshes on the glass per timeline frame (after the first two seconds): 30 fps, a 120 Hz panel, a link at 30 Hz. The
/// window turn starts up to 4 ms after the link's callback and draws for 3 ms plus up to `draw_jitter_us`; the engine
/// composes ahead into the slot queue (one compose in `spike_every` takes 9 ms longer).
fn holds(draw_jitter_us: i64, spike_every: u64, seed: u64) -> Vec<i64> {
    const PHASE: i64 = 1_234;
    const VSYNC: i64 = 8_333;
    const LINK: i64 = 4 * VSYNC;
    const POLL_US: i64 = 2_000;
    let mut rng = seed;
    let mut rand = |n: i64| -> i64 {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((rng >> 33) as i64) % n.max(1)
    };
    let end = 20_000_000;
    let (mut pacer, mut ps) = (DisplayPacer::default(), PresentSlots::default());
    let mut queue: SlotQueue<i64> = SlotQueue::default();
    let mut slot_tick: Option<DisplayTick> = None;
    let mut seen_at = i64::MIN;
    let mut last_composed = i64::MIN;
    let mut composes = 0u64;
    let (mut poll, mut busy_until) = (0i64, 0i64);
    let mut inflight: Option<(i64, i64, i64)> = None;
    // (glass time, picture) of every present.
    let mut glass: Vec<(i64, i64)> = Vec::new();
    // The link: callback number, and the turn it started (start time, target).
    let mut callback = 0i64;
    let mut waiting: Option<(i64, i64)> = None;
    // A draw in flight: (end time, target, picture).
    let mut drawing: Option<(i64, i64, i64)> = None;
    let mut now = 0i64;
    while now < end {
        now += 250;
        if let Some((_, tag, picture)) = inflight.filter(|(r, ..)| *r <= now) {
            queue.push(tag, picture);
            inflight = None;
        }
        let new_slot = slot_tick.is_some_and(|t| t.at_us != seen_at);
        if now >= busy_until && (now >= poll || new_slot) {
            poll = now + POLL_US;
            if let Some(tick) = slot_tick {
                seen_at = tick.at_us;
                let picture =
                    pacer.position(Some(tick), now, micros(now), PlaybackRate::FORWARD, FD30).frame_index(FD30);
                if picture != last_composed {
                    last_composed = picture;
                    composes += 1;
                    let mut took = 1_200 + rand(1_200);
                    // check-change T1: `% spike_every == 0` became `is_multiple_of` (clippy); same behaviour, the condition is guarded by spike_every > 0.
                    if spike_every > 0 && composes.is_multiple_of(spike_every) {
                        took += 9_000;
                    }
                    busy_until = now + took;
                    inflight = Some((now + took, tick.present_us.unwrap_or(0), picture));
                }
            }
        }
        // The link calls back right after the vsync one link interval before its target. A callback that finds the window
        // still drawing is lost.
        let at = PHASE + callback * LINK + 300;
        if now >= at {
            callback += 1;
            if drawing.is_none() && waiting.is_none() {
                waiting = Some((at + rand(4_001), PHASE + callback * LINK));
            }
        }
        // The turn of a callback takes the frame of its target from the queue and draws.
        if let Some((start, target)) = waiting.filter(|(s, _)| *s <= now) {
            waiting = None;
            let picture = queue.take_for(target, LINK).unwrap_or(0);
            drawing = Some((now.max(start) + 3_000 + rand(draw_jitter_us.max(1)), target, picture));
        }
        // The draw ends: the present is made for the target (the system shows it at the first vsync from half a refresh
        // before the target on, once the image is ready).
        if let Some((done, target, picture)) = drawing.filter(|(d, ..)| *d <= now) {
            drawing = None;
            let earliest = (done + 1_000).max(target - VSYNC / 2);
            let first = PHASE + (earliest - PHASE + VSYNC - 1).div_euclid(VSYNC) * VSYNC;
            let last = glass.last().map_or(i64::MIN / 2, |g| g.0);
            glass.push((first.max(last + VSYNC), picture));
            let seq = glass.len() as u64 - 1;
            slot_tick = Some(ps.presented_on_link(seq, target, LINK));
        }
    }
    let mut shown = Vec::new();
    let (mut current, mut next, mut k) = (0, 0, 0i64);
    while PHASE + k * VSYNC < end - 200_000 {
        let v = PHASE + k * VSYNC;
        while next < glass.len() && glass[next].0 <= v {
            current = glass[next].1;
            next += 1;
        }
        if v > 2_000_000 {
            shown.push(current);
        }
        k += 1;
    }
    let mut out = Vec::new();
    let mut run = 1;
    for w in shown.windows(2) {
        if w[0] == w[1] {
            run += 1;
        } else {
            out.push(run);
            run = 1;
        }
    }
    out.split_off(1.min(out.len()))
}

fn histogram(h: &[i64]) -> BTreeMap<i64, usize> {
    let mut m = BTreeMap::new();
    for x in h {
        *m.entry(*x).or_insert(0) += 1;
    }
    m
}

#[test]
fn thirty_fps_on_a_content_rate_link_holds_four_refreshes_however_long_the_turn_takes() {
    // Turns of 3 to 23 ms: up to almost three refreshes of a 120 Hz panel, where a present per refresh slips.
    for seed in 1..=6 {
        let h = holds(20_000, 0, seed);
        assert!(h.len() > 500, "seed {seed}: only {} frames", h.len());
        assert!(h.iter().all(|&x| x == 4), "seed {seed}: refreshes per frame {:?} (want only 4)", histogram(&h));
    }
}

#[test]
fn a_late_compose_keeps_the_cadence_on_the_link() {
    for seed in 1..=3 {
        let h = holds(8_000, 25, seed);
        assert!(h.iter().all(|&x| x == 4), "spikes seed {seed}: refreshes per frame {:?}", histogram(&h));
    }
}
