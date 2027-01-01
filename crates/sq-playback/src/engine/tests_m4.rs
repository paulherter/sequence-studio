// SPDX-License-Identifier: GPL-3.0-or-later
//! Check M4: a paused seek decodes the picture a Play will read (the proxy, below Full quality) first and shows it, so a
//! Play right after the seek finds the proxy decoder open and positioned. Today the paused seek reads only the original
//! (a 4K software decode of 250-690 ms) and the proxy lane waits for it, so Play cold-starts the proxy decoder.

use super::proxy_picture::ProxyUse;
use super::testkit::*;
use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use sq_media::video_decoding::DecodeScale;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn a() -> sq_core_time::Id {
    id(100)
}

fn starts_at(log: &FileLog, frame: usize) -> usize {
    log.ranges().iter().filter(|r| r.0 == frame).count()
}

#[test]
fn play_right_after_a_paused_seek_shows_its_first_frames_on_time() {
    let rig = Rig::new(|_| {});
    // The original is slow (a 4K software decode), the proxy is quick.
    let original = rig.opener.add("a.mov", 500, Duration::from_millis(300));
    let proxy = rig.opener.add_proxy("a.mov", 500);
    rig.media(&[(a(), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![clip(10, a(), 0, 0, 20)]]), HashMap::new());
    rig.handle.set_proxy_use(ProxyUse { scrubbing: true, playback: true });
    rig.handle.set_quality(DecodeScale::Half);
    rig.handle.seek(Time::ZERO);
    rig.wait("the proxy is open and frame 0 is settled", |e| e.proxy_open(a()) && e.is_frame_settled());

    let target = Time::new(40, 25);
    let seeked = Instant::now();
    rig.handle.seek(target);
    // The proxy picture of the paused frame arrives long before the original's 300 ms decode ends.
    while starts_at(&proxy, 40) == 0 && seeked.elapsed() < Duration::from_millis(250) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        starts_at(&proxy, 40) >= 1,
        "the paused seek did not decode the playback picture first: proxy {:?}, original {:?}",
        proxy.ranges(),
        original.ranges()
    );
    assert_eq!(proxy.opens.load(Ordering::SeqCst), 1, "one proxy decoder");

    // Play 50 ms after the seek: the first frame comes from the decoder that is already open and positioned.
    std::thread::sleep(Duration::from_millis(50).saturating_sub(seeked.elapsed()));
    rig.handle.play(PlaybackRate::FORWARD);
    rig.wait("playing shows a frame", |e| e.is_showing_exact_frame());
    assert_eq!(proxy.opens.load(Ordering::SeqCst), 1, "Play reopened the proxy decoder");
    assert_eq!(starts_at(&proxy, 40), 1, "Play decoded the seek frame again: {:?}", proxy.ranges());
}
