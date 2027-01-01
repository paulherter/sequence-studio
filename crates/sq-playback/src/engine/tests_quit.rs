// SPDX-License-Identifier: GPL-3.0-or-later
//! Closing the program monitor (Quit) while a file hangs on a sleeping or unplugged disk.

use super::testkit::{Rig, clip, id, timeline};
use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const FILE: &str = "sleeping.mov";

/// How long the drop takes while `FILE` hangs for six seconds.
fn drop_time(play: bool, decode: Duration, open_ms: usize) -> Duration {
    let rig = Rig::new(|_| {});
    let log = rig.opener.add(FILE, 500, decode);
    log.open_ms.store(open_ms, std::sync::atomic::Ordering::SeqCst);
    rig.media(&[(id(100), FILE)]);
    rig.handle.set_timeline(timeline(vec![vec![clip(10, id(100), 0, 0, 10)]]), HashMap::new());
    if play {
        rig.handle.play(PlaybackRate::FORWARD);
    } else {
        rig.handle.seek(Time::seconds(2));
    }
    std::thread::sleep(Duration::from_millis(300)); // the file is being read by now
    let t = Instant::now();
    drop(rig);
    t.elapsed()
}

#[test]
fn quit_does_not_wait_for_a_decode_on_a_sleeping_disk() {
    for play in [false, true] {
        let t = drop_time(play, Duration::from_secs(6), 0);
        assert!(t < Duration::from_secs(2), "playing {play}: the drop waited {t:?}");
    }
}

#[test]
fn quit_does_not_wait_for_a_file_that_opens_on_a_sleeping_disk() {
    let t = drop_time(false, Duration::ZERO, 6000);
    assert!(t < Duration::from_secs(2), "the drop waited {t:?}");
}
