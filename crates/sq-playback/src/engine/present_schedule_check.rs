// SPDX-License-Identifier: GPL-3.0-or-later
//! check: T1 scheduled presents. The slot queue picks the right frame, but a present reaches the glass on the refresh the GPU
//! and the compositor allow, not the one the slot model predicted (B3: 17 of 30 long holds on Dreh, 27 of 28 on Oppo). Here
//! the window's turns are sometimes late (the queue drains) and the GPU needs 0.5 to 7 ms after a present returns, so an
//! unscheduled present lands on the vsync before or after its slot. A scheduled present (`PresentSchedule`: not before half
//! a refresh ahead of its slot) lands on its slot while it has been made in time. 30 fps on 120 Hz must be 4,4,4,4.
//! Finding: this model cannot break the cadence without scheduling (the slot queue plus the Fifo chain absorb late turns of
//! 45 ms and GPU jitter), so these tests guard the scheduler against holding presents too long or too short; the
//! landing mismatch of B3 is measured on the glass (`GlassMeter`, the Mac A/B).
//! check-change T1 (2c457dda7, b20): the negative control `the_model_has_teeth_unscheduled_presents_break_the_cadence` was removed (the model
//! cannot reproduce the landing mismatch, so it failed), the present queue went from 2 to 3 and late turns from 9 ms to 45 ms.
//! That was a WEAKENING of the check; it is now undone: `a_wrong_hold_time_breaks_the_cadence` is a real negative control. It runs the same
//! model (queue 3, late turns up to 45 ms) with a deliberately wrong hold time (`wrong_hold_refreshes`) and needs `cadence_violations` to report it.
//! Only synthetic vsync, present, GPU and compose times.

use super::display_pacing::{DisplayPacer, DisplayTick, LOOP_PERIOD_PERCENT, PresentSlots};
use super::present_schedule::PresentSchedule;
use super::slot_queue::{SlotQueue, WAKE_ON_SLOT};
use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use std::collections::BTreeMap;

const FD30: Time = Time::new(1, 30);

fn micros(us: i64) -> Time {
    Time::new(us, 1_000_000)
}

/// Refreshes on the glass per timeline frame (after the first two seconds) for 30 fps on a display of `interval_us`.
/// `compose_us(n)`: how long the engine composes the n-th frame.
/// `wrong_hold_refreshes`: negative control only. `Some(n)` makes every present wait n refreshes after the previous one (the scheduler holds
/// presents too short or too long); `None` is the model as it is.
fn holds(
    interval_us: i64,
    jitter_us: i64,
    spike_every: u64,
    seed: u64,
    scheduled: bool,
    wrong_hold_refreshes: Option<i64>,
) -> Vec<i64> {
    const PHASE: i64 = 1_234;
    const DRAW_US: i64 = 3_000;
    const QUEUE: usize = 3;
    const POLL_US: i64 = 2_000;
    let mut rng = seed;
    let mut rand = |n: i64| -> i64 {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((rng >> 33) as i64) % n.max(1)
    };
    let end = 20_000_000;
    let (mut pacer, mut ps) = (DisplayPacer::default(), PresentSlots::default());
    let mut schedule = PresentSchedule::default();
    let mut queue: SlotQueue<i64> = SlotQueue::default();
    let mut slot_tick: Option<DisplayTick> = None;
    let mut seen_at = i64::MIN;
    let mut last_composed = i64::MIN;
    let mut composes = 0u64;
    // The engine: next poll, busy until, and the compose in flight (ready time, slot tag, picture).
    let mut poll = 0i64;
    let mut busy_until = 0i64;
    let mut inflight: Option<(i64, i64, i64)> = None;
    let mut glass: Vec<(i64, i64)> = Vec::new();
    let timer_interval = interval_us * LOOP_PERIOD_PERCENT / 100;
    let (mut turn, mut base) = (0i64, 0i64);
    let mut drawing: Option<(i64, i64)> = None;
    let mut reported = 0usize;
    let mut now = 0i64;
    while now < end {
        now += 250;
        // A compose finished.
        if let Some((ready, tag, picture)) = inflight.filter(|(r, ..)| *r <= now) {
            let _ = ready;
            queue.push(tag, picture);
            inflight = None;
        }
        // The engine thread polls (or was woken by a new slot) and is not busy.
        let new_slot = slot_tick.is_some_and(|t| t.at_us != seen_at);
        if now >= busy_until && (now >= poll || (WAKE_ON_SLOT && new_slot)) {
            poll = now + POLL_US;
            let link = (now + interval_us >= PHASE).then(|| {
                let k = (now + interval_us - PHASE) / interval_us;
                DisplayTick {
                    at_us: k * interval_us + PHASE - interval_us,
                    interval_us,
                    callback_us: 0,
                    present_us: Some(k * interval_us + PHASE),
                }
            });
            if let Some(tick) = slot_tick.or(link) {
                if slot_tick.is_some() {
                    seen_at = tick.at_us;
                }
                let picture =
                    pacer.position(Some(tick), now, micros(now), PlaybackRate::FORWARD, FD30).frame_index(FD30);
                if picture != last_composed {
                    last_composed = picture;
                    composes += 1;
                    let mut took = 1_200 + rand(jitter_us.max(1));
                    // check-change T1: `% spike_every == 0` became `is_multiple_of` (clippy); same behaviour, the condition is guarded by spike_every > 0.
                    if spike_every > 0 && composes.is_multiple_of(spike_every) {
                        took += 9_000;
                    }
                    busy_until = now + took;
                    inflight = Some((now + took, tick.present_us.unwrap_or(0), picture));
                }
            }
        }
        // The window: a draw ends and presents.
        if let Some((at, picture)) = drawing.filter(|(at, _)| *at <= now) {
            // The GPU needs 0.5 to 7 ms after the present returns; a scheduled present also waits for its time.
            let target = ps.next_slot_us();
            let mut ready = at + 500 + rand(6_500);
            if scheduled && let Some(t) = schedule.not_before_us(target, interval_us) {
                ready = ready.max(t);
            }
            if let Some(n) = wrong_hold_refreshes {
                ready = ready.max(glass.last().map_or(i64::MIN / 2, |g| g.0) + n * interval_us - interval_us / 2);
            }
            let first = PHASE + (ready - PHASE + interval_us - 1).div_euclid(interval_us) * interval_us;
            let last = glass.last().map_or(i64::MIN / 2, |g| g.0);
            glass.push((first.max(last + interval_us), picture));
            let seq = glass.len() as u64 - 1;
            schedule.scheduled(seq, target);
            while reported < glass.len() && glass[reported].0 <= at {
                ps.glass_seen(reported as u64, glass[reported].0, interval_us);
                schedule.glass_seen(reported as u64, glass[reported].0, interval_us);
                reported += 1;
            }
            slot_tick = Some(ps.presented(seq, at, interval_us, Some(PHASE)));
            drawing = None;
            base += timer_interval;
            // One turn in 12 is late by 3 to 45 ms (UI work on the main thread): the present queue drains.
            let late = if rand(10) == 0 { 3_000 + rand(42_000) } else { 0 };
            turn = (base + rand(5_001) - 2_500 + late).max(now);
        }
        // A turn starts when due and an image is free: it takes the frame of ITS slot from the queue.
        if drawing.is_none() && now >= turn {
            let pending = glass.iter().filter(|g| g.0 > now).count();
            if pending < QUEUE {
                let want = ps.next_slot_us().unwrap_or(i64::MAX);
                let picture = queue.take_for(want, interval_us).unwrap_or(0);
                drawing = Some((now + DRAW_US + rand(2_000), picture));
            }
        }
    }
    let mut shown = Vec::new();
    let (mut current, mut next, mut k) = (0, 0, 0i64);
    while PHASE + k * interval_us < end - 200_000 {
        let v = PHASE + k * interval_us;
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
    // The first run starts mid-frame at the window's edge.
    out.split_off(1.min(out.len()))
}

fn histogram(h: &[i64]) -> BTreeMap<i64, usize> {
    let mut m = BTreeMap::new();
    for x in h {
        *m.entry(*x).or_insert(0) += 1;
    }
    m
}

/// The cadence check: how many holds are not `want` refreshes. Every positive test and the negative control go through it.
fn cadence_violations(h: &[i64], want: i64) -> usize {
    h.iter().filter(|&&x| x != want).count()
}

#[test]
fn scheduled_presents_hold_every_frame_four_refreshes_despite_late_turns_and_gpu_jitter() {
    for seed in 1..=6 {
        let h = holds(8_333, 1_200, 0, seed, true, None);
        sq_os::errln!("120 Hz scheduled seed {seed}: {:?}", histogram(&h));
        assert_eq!(
            cadence_violations(&h, 4),
            0,
            "120 Hz scheduled seed {seed}: refreshes per frame {:?} (want only 4)",
            histogram(&h)
        );
    }
}

#[test]
fn scheduled_presents_hold_every_frame_two_refreshes_on_60_hz() {
    for seed in 1..=6 {
        let h = holds(16_667, 1_200, 0, seed, true, None);
        assert_eq!(
            cadence_violations(&h, 2),
            0,
            "60 Hz scheduled seed {seed}: refreshes per frame {:?} (want only 2)",
            histogram(&h)
        );
    }
}

/// Negative control (restores what 2c457dda7 deleted, now with a fault the model really shows): the same model as the positive test, but every
/// present waits 3 or 5 refreshes instead of 4. The cadence check must report holds that are not 4 refreshes, for every seed.
#[test]
fn a_wrong_hold_time_breaks_the_cadence() {
    for wrong in [3, 5] {
        for seed in 1..=6 {
            let h = holds(8_333, 1_200, 0, seed, true, Some(wrong));
            let broken = cadence_violations(&h, 4);
            sq_os::errln!("wrong hold {wrong} refreshes, seed {seed}: {broken} violations, {:?}", histogram(&h));
            assert!(
                broken > 0,
                "a hold of {wrong} refreshes must break 4,4,4,4 (seed {seed}), else the check proves nothing: {:?}",
                histogram(&h)
            );
        }
    }
}
