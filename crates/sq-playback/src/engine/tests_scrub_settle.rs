// SPDX-License-Identifier: GPL-3.0-or-later
//! check: T21-F1. A scrub that ends while a decode of the wanted frame is still running in the decoder's preview mode:
//! the picture arrives after the scrub, stamped `Preview`, and is dropped (only exact pictures show while paused). The
//! frame must decode again and settle; it used to stay unsettled for good (no picture, no error, nothing in flight).

use super::testkit::{Rig, clip, id, timeline};
use sq_core_time::Time;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Scrubs to a far frame first (its preview picture shows and is cached, so the end of the scrub empties the monitor), then
/// to `frame`, and ends the scrub as soon as the decode for `frame` has started (it takes `delay`, so it ends after the
/// scrub). Then waits for the exact frame.
fn scrub_ends_during_the_decode(frame: i64, delay: Duration) {
    let rig = Rig::new(|_| {});
    let log = rig.opener.add_previewing("a.mov", 500, delay);
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![clip(10, id(1), 0, 0, 20)]]), HashMap::new());
    rig.wait("the first frame", |e| e.position() == Time::ZERO && e.is_frame_settled());
    let before = log.ranges().len();
    let far = (frame + 200) % 500;
    rig.handle.begin_scrub();
    rig.handle.scrub(Time::new(far, 25));
    rig.wait("the far scrub frame", move |e| e.position() == Time::new(far, 25) && e.is_frame_settled());
    let before = log.ranges().len().max(before);
    rig.handle.scrub(Time::new(frame, 25));
    let end = Instant::now() + Duration::from_secs(5);
    while !log.ranges().iter().skip(before).any(|r| r.0 as i64 <= frame && r.1 as i64 >= frame) {
        assert!(Instant::now() < end, "no decode of frame {frame} started: {:?}", log.ranges());
        std::thread::sleep(Duration::from_millis(1));
    }
    rig.handle.end_scrub();
    rig.wait("the exact frame after the scrub", move |e| e.position() == Time::new(frame, 25) && e.is_frame_settled());
    let exact = rig.handle.query(|e| e.is_showing_exact_frame());
    assert_eq!(exact, Some(true), "check: T21-F1: the frame after the scrub is not the exact one");
}

#[test]
fn check_t21_f1_a_preview_picture_that_arrives_after_the_scrub_decodes_again() {
    scrub_ends_during_the_decode(57, Duration::from_millis(150));
}

/// The same race at many scrub targets and decode times (inside a GOP, on a sync sample, short and long decodes).
#[test]
fn check_t21_f1_any_scrub_that_ends_during_a_preview_decode_settles() {
    for (frame, ms) in [(40, 40), (41, 80), (49, 20), (60, 120), (133, 60), (250, 30), (499, 50)] {
        scrub_ends_during_the_decode(frame, Duration::from_millis(ms));
    }
}
