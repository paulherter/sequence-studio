// SPDX-License-Identifier: GPL-3.0-or-later
//! check: B34-2. A media item is relinked while the proxy of its old file still opens: the late answer for the old path is
//! dropped, and the new file's proxy must open all the same (the dropped answer freed the "opening" mark and asked for
//! nothing, so the new file played and scrubbed from its original until the proxy settings changed).

use super::proxy_picture::ProxyUse;
use super::testkit::{Rig, clip, id, timeline};
use sq_core_time::Time;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn check_b34_2_a_relink_during_the_proxy_open_still_opens_the_new_proxy() {
    let rig = Rig::new(|_| {});
    rig.opener.add("a.mov", 500, Duration::ZERO);
    rig.opener.add("b.mov", 500, Duration::ZERO);
    let old_proxy = rig.opener.add_proxy("a.mov", 500);
    let new_proxy = rig.opener.add_proxy("b.mov", 500);
    old_proxy.open_ms.store(400, Ordering::SeqCst);
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![clip(10, id(1), 0, 0, 20)]]), HashMap::new());
    rig.handle.set_proxy_use(ProxyUse { scrubbing: true, playback: true });
    rig.wait("the first frame of the old file", |e| e.position() == Time::ZERO && e.is_frame_settled());
    assert_eq!(old_proxy.opens.load(Ordering::SeqCst), 1, "the old proxy is opening (it takes 400 ms)");
    assert_eq!(rig.handle.query(|e| e.proxy_open(id(1))), Some(false), "the old proxy is not open yet");
    // Relink while the old proxy opens: the new original opens at once, the old proxy's answer comes later.
    rig.media(&[(id(1), "b.mov")]);
    rig.wait("the new file's proxy is open", |e| e.proxy_open(id(1)));
    assert_eq!(new_proxy.opens.load(Ordering::SeqCst), 1, "check: B34-2: the new file's proxy opened once");
    rig.handle.begin_scrub();
    rig.handle.scrub(Time::new(30, 25));
    rig.wait("the scrub reads the new proxy", |e| e.wanted_keys().iter().all(|k| k.proxy) && e.is_frame_settled());
    assert!(new_proxy.ranges().contains(&(30, 30)), "the new proxy decoded the scrub frame: {:?}", new_proxy.ranges());
    assert!(old_proxy.ranges().is_empty(), "the old file's proxy decoded nothing: {:?}", old_proxy.ranges());
}
