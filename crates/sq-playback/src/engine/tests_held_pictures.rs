// SPDX-License-Identifier: GPL-3.0-or-later
//! A window that holds pictures and takes no new ones (slow, hidden, on another space) while the engine plays at 2x and is
//! then sent through quick seeks: the engine neither waits for a free texture nor leaves the newest picture out, and the
//! number of textures stays bounded.

use super::display_pacing::{DisplayTiming, PresentSlots};
use super::testkit::*;
use sq_core_edit::playback::PlaybackRate;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_micros(8_333);
/// Pictures the window holds: one it copies, one on the glass, one it reads back.
const WINDOW: usize = 3;
/// The slot queue's four, the newest picture, the one being drawn.
const ENGINE: usize = 6;

#[test]
fn a_window_that_holds_every_picture_neither_stops_the_engine_nor_hides_the_newest() {
    let Ok(gpu) = sq_gpu::gpu::Gpu::new() else {
        sq_os::skip_test!("skipped: no GPU adapter");
    };
    let timing = Arc::new(DisplayTiming::default());
    let shared = Arc::clone(&timing);
    let rig = Rig::new(move |d| {
        d.gpu = Some(gpu);
        d.display = Some(shared);
    });
    rig.opener.add("a.mov", 250, Duration::ZERO);
    rig.media(&[(id(100), "a.mov")]);
    let t = timeline(vec![vec![clip(10, id(100), 0, 0, 8)]]);
    let fd = t.frame_duration();
    let content_us = fd.value() * 1_000_000 / fd.timescale();
    rig.handle.set_timeline(t, HashMap::new());
    rig.wait("the first frame", |e| e.is_frame_settled());

    // 1.5 s at 2x: the display ticks and names slots, the window holds its first pictures and never asks for another one.
    let mut held = Vec::new();
    let (mut slots, mut seq, mut next_slot) = (PresentSlots::default(), 0, i64::MIN);
    rig.handle.play(PlaybackRate::new(2, 1));
    let began = Instant::now();
    let mut longest_wait = Duration::ZERO;
    let (mut newest, mut newest_at) = (0, began);
    while began.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(REFRESH);
        let now = Instant::now();
        timing.link_tick(now, now + REFRESH, REFRESH);
        let glass = timing.micros(now + REFRESH);
        if glass >= next_slot {
            next_slot = glass + content_us;
            timing.slot_tick(slots.presented_on_link(seq, next_slot, content_us));
            seq += 1;
        }
        let Some(s) = rig.handle.latest_shown() else { continue };
        if s.generation != newest {
            newest = s.generation;
            newest_at = now;
            if held.len() < WINDOW {
                held.push(s);
            }
        }
        longest_wait = longest_wait.max(now - newest_at);
    }
    assert_eq!(held.len(), WINDOW);
    assert!(longest_wait < Duration::from_millis(500), "the engine stood still for {longest_wait:?}");
    assert!(newest > 15, "only {newest} pictures in 1.5 s");

    // Quick seeks, the window still holding: each position's own picture arrives.
    for n in [5, 120, 33, 180, 60, 150, 12, 90] {
        rig.handle.seek(fd * n);
    }
    rig.handle.pause();
    let end = Instant::now() + Duration::from_secs(3);
    while !rig.handle.latest_shown().is_some_and(|s| s.position == fd * 90 && s.exact) {
        assert!(Instant::now() < end, "the newest picture is missing: {:?}", rig.handle.status());
        std::thread::sleep(Duration::from_millis(2));
    }
    let count = rig.handle.query(|e| e.output_textures()).expect("the engine answers");
    assert!(count <= WINDOW + ENGINE, "{count} output textures");
}
