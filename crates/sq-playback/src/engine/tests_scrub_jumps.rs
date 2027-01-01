// SPDX-License-Identifier: GPL-3.0-or-later
//! A fast drag of the playhead crosses many cuts. The decode of a cut already left must not run its GOP to the end while the
//! picture under the playhead waits behind it (a real project with 4K long-GOP clips froze for up to 1.4 s).

use super::testkit::{FileLog, Rig, clip, id, timeline};
use sq_core_time::{Id, Time};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const PER_PICTURE: Duration = Duration::from_millis(30);

fn at(frame: i64) -> Time {
    Time::new(frame, 25)
}

fn streamed(log: &FileLog) -> usize {
    log.streamed.load(Ordering::SeqCst)
}

fn wait_streamed(log: &FileLog, n: usize) {
    let end = Instant::now() + Duration::from_secs(5);
    while streamed(log) < n {
        assert!(Instant::now() < end, "only {} of {n} pictures decoded", streamed(log));
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `a.mov` for 10 s, then `b.mov` for 10 s, both with a sync sample every 10 frames and `PER_PICTURE` per picture; scrubbing.
fn two_files() -> (Rig, Arc<FileLog>, Arc<FileLog>) {
    let rig = Rig::new(|_| {});
    let a = rig.opener.add_streaming("a.mov", 500, PER_PICTURE);
    let b = rig.opener.add_streaming("b.mov", 500, PER_PICTURE);
    rig.media(&[(id(1), "a.mov"), (id(2), "b.mov")]);
    rig.handle
        .set_timeline(timeline(vec![vec![clip(10, id(1), 0, 0, 10), clip(11, id(2), 0, 10, 10)]]), HashMap::new());
    rig.handle.query(|e| e.stop_filling_for_test());
    rig.handle.begin_scrub();
    for frame in [300, 20] {
        rig.handle.scrub(at(frame));
        settle(&rig, frame);
    }
    (rig, a, b)
}

fn settle(rig: &Rig, frame: i64) {
    rig.wait("the scrub frame", move |e| e.position() == at(frame) && e.is_frame_settled());
}

fn left_the_monitor(rig: &Rig, media: Id) -> bool {
    rig.handle.query(move |e| e.wanted_keys().iter().all(|k| k.media != media)).unwrap_or(false)
}

#[test]
fn a_scrub_to_another_place_of_the_file_stops_the_decode_it_left() {
    let (rig, a, _) = two_files();
    let before = streamed(&a);
    rig.handle.scrub(at(109)); // ten pictures from the sync sample 100
    wait_streamed(&a, before + 2);
    rig.handle.scrub(at(209)); // ten more, from 200
    settle(&rig, 209);
    let decoded = streamed(&a) - before;
    assert!(decoded <= 15, "{decoded} pictures decoded: the GOP of frame 109 ran on after the playhead had left it");
}

#[test]
fn a_scrub_to_another_file_stops_the_decode_of_the_file_it_left() {
    let (rig, a, _) = two_files();
    let before = streamed(&a);
    rig.handle.scrub(at(109));
    wait_streamed(&a, before + 2);
    rig.handle.scrub(at(309));
    settle(&rig, 309);
    assert!(left_the_monitor(&rig, id(1)));
    let decoded = streamed(&a) - before;
    assert!(decoded <= 5, "{decoded} pictures of a file decoded that is not on screen any more");
}

#[test]
fn a_scrub_inside_the_gop_keeps_the_decode_that_leads_to_it() {
    let (rig, a, _) = two_files();
    let before = streamed(&a);
    rig.handle.scrub(at(105));
    wait_streamed(&a, before + 2);
    rig.handle.scrub(at(108));
    settle(&rig, 108);
    let decoded = streamed(&a) - before;
    assert!(decoded <= 9, "{decoded} pictures for the nine frames 100 to 108: the GOP started again");
}

/// A drag faster than every decode: each decode gives its first picture before it makes way, so the monitor keeps moving.
#[test]
fn a_drag_faster_than_the_decoder_keeps_showing_pictures() {
    let (rig, _, _) = two_files();
    let mut shown = BTreeSet::new();
    for n in 1..=24i64 {
        rig.handle.scrub(at(20 + n * 9));
        std::thread::sleep(Duration::from_millis(25));
        if let Some(f) = rig.handle.latest_shown() {
            shown.insert(f.position);
        }
    }
    assert!(shown.len() >= 8, "{} different pictures in 24 steps", shown.len());
}
