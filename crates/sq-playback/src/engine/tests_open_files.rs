// SPDX-License-Identifier: GPL-3.0-or-later
//! A project with many clips played through: the files behind the playhead close again. Each open 4K file keeps about a
//! gigabyte in the system's decoder process; kept open for good they filled 32 GB within a minute of playing.

use super::memory_budget::MemoryBudget;
use super::testkit::{Rig, clip, id, timeline};
use sq_core_edit::playback::PlaybackRate;
use sq_core_time::Time;
use std::collections::HashMap;
use std::time::Duration;

const FILES: i64 = 14;

/// The limit the app sets on a machine with 32 GB, on a timeline that shows a new file every second.
#[test]
fn files_behind_the_playhead_close_on_a_machine_with_32_gb() {
    let rig = Rig::new(|d| d.idle_decoders = MemoryBudget::new(32 << 30).idle_decoders());
    let media = |n: i64| id(100 + n as u128);
    let names: Vec<String> = (0..FILES).map(|n| format!("{n}.mov")).collect();
    for name in &names {
        rig.opener.add(name, 50, Duration::ZERO);
    }
    rig.media(&names.iter().enumerate().map(|(n, name)| (media(n as i64), name.as_str())).collect::<Vec<_>>());
    let clips = (0..FILES).map(|n| clip(10 + n as u128, media(n), 0, n, 1)).collect();
    rig.handle.set_timeline(timeline(vec![clips]), HashMap::new());
    rig.handle.play(PlaybackRate::FORWARD);
    std::thread::sleep(Duration::from_secs(8));
    rig.wait("11.5 s played", |e| e.position() >= Time::new(23, 2));
    let open: Vec<i64> =
        rig.handle.query(move |e| (0..FILES).filter(|n| e.is_open(media(*n))).collect()).expect("the engine answers");
    assert!(!open.contains(&0) && !open.contains(&1), "files played 9 s ago and more are still open: {open:?}");
    assert!(open.contains(&11), "the file on screen is open: {open:?}");
}
