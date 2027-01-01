// SPDX-License-Identifier: GPL-3.0-or-later
//! While playing, the render thread neither looks at a LUT file nor reads one: they are loaded ahead in the background, and an
//! import leaves them alone.

use super::testkit::{Rig, id, timeline};
use sq_core_color::ClipGradeExt;
use sq_core_edit::playback::PlaybackRate;
use sq_core_model::{Clip, ClipColor, LUTRef, TrackKind};

use sq_core_time::{SequentialIds, Time, TimeRange, Vec2};
use sq_gpu::gpu::Gpu;
use sq_render::color::clip_pipeline::{CachingLutProvider, LutStamp};
use sq_render::compositor::LayerColorResolver;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

type Log = Arc<Mutex<Vec<(ThreadId, String)>>>;

fn note(log: &Log, what: String) {
    log.lock().unwrap_or_else(PoisonError::into_inner).push((std::thread::current().id(), what));
}

/// 40 frames of media `media` with a LUT file as its look.
fn looked(n: u128, media: u128, from: i64, lut: &str) -> Clip {
    let at = Time::new(from, 25);
    let mut c = Clip::new(id(n), "c", id(media), TrackKind::Video, TimeRange::new(at, Time::new(40, 25)), at);
    c.animation.scale.value = Vec2::new(4.0, 4.0);
    let mut color = ClipColor::default();
    color.edit_effects(|fx| fx[0].creative.look = Some(LUTRef::File { path: lut.into() }));
    c.set_color(&color, None, &mut SequentialIds::default());
    c
}

#[test]
fn playing_reads_no_lut_file_on_the_render_thread_also_after_an_import() {
    let Ok(gpu) = Gpu::new() else {
        sq_os::skip_test!("skipped: no GPU adapter");
    };
    let log = Log::default();
    let (reads, looks) = (Arc::clone(&log), Arc::clone(&log));
    let luts = CachingLutProvider::new(
        Some(Box::new(move |p: &str| {
            note(&reads, format!("read {p}"));
            let v = if p.contains("light") { "0.9 0.9 0.9\n" } else { "0.2 0.2 0.2\n" };
            Some(format!("LUT_3D_SIZE 2\n{}", v.repeat(8)).into_bytes())
        })),
        Box::new(|_| None),
        Some(Box::new(move |p: &str| {
            note(&looks, format!("look at {p}"));
            Some(LutStamp { modified: None, size: 1 })
        })),
    );
    let rig = Rig::new(move |d| {
        d.gpu = Some(gpu);
        d.color = Some(Arc::new(LayerColorResolver::new(Some(Arc::new(luts)), Arc::new(|_| None))));
    });
    rig.opener.add("a.mov", 100, Duration::from_millis(2));
    rig.opener.add("b.mov", 100, Duration::from_millis(2));
    rig.media(&[(id(1), "a.mov"), (id(2), "b.mov")]);
    rig.handle.set_timeline(
        timeline(vec![vec![looked(10, 1, 0, "dark.cube"), looked(11, 2, 40, "light.cube")]]),
        HashMap::new(),
    );
    rig.wait("the first picture", |e| e.is_picture_settled());
    rig.handle.play(PlaybackRate::FORWARD);
    rig.wait("playback has begun", |e| e.position() > Time::new(5, 25));
    log.lock().unwrap_or_else(PoisonError::into_inner).clear();
    rig.media(&[(id(1), "a.mov"), (id(2), "b.mov"), (id(3), "imported.mov")]);
    // The log up to a frame of the second clip, taken on the render thread itself while it plays.
    let taken: Arc<Mutex<Option<Vec<String>>>> = Arc::default();
    let (from, into) = (Arc::clone(&log), Arc::clone(&taken));
    rig.wait("the second clip", move |e| {
        if e.position() < Time::new(60, 25) {
            return false;
        }
        let here = std::thread::current().id();
        let all = from.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = all.iter().filter(|(t, _)| *t == here).map(|(_, w)| w.clone()).collect();
        into.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(mine);
        true
    });
    let mine = taken.lock().unwrap_or_else(PoisonError::into_inner).take().expect("taken");
    assert!(mine.is_empty(), "{} times on the render thread, first {:?}", mine.len(), mine.first());
    let all = log.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(all.iter().filter(|(_, w)| w == "read light.cube").count(), 1, "the second look is read once, ahead");
    assert!(!all.iter().any(|(_, w)| w == "read dark.cube"), "the import made the first look be read again");
}
