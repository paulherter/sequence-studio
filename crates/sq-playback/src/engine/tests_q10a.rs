// SPDX-License-Identifier: GPL-3.0-or-later
//! A stabilized clip whose data is late: what the monitor shows after a failure and when the data arrives.

use super::handle::GyroHook;
use super::testkit::{Rig, clip, id, timeline};
use sq_core_masks::stabilize_effect::{GyroflowOptions, STABILIZE_KIND, STABILIZE_METHOD_KEY};
use sq_core_model::{AnimatedProperty, ClipEffect};
use sq_core_time::{Id, Time};
use sq_render::program::{GyroMaps, GyroReadiness, WarpMap};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Fake {
    state: Mutex<GyroReadiness>,
    observers: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

impl GyroMaps for Fake {
    fn readiness(&self, _: &str, _: &GyroflowOptions, _: Duration) -> GyroReadiness {
        self.state.lock().unwrap().clone()
    }
    fn map(&self, _: &str, _: &GyroflowOptions, _: i64, _: bool) -> Option<Arc<WarpMap>> {
        (*self.state.lock().unwrap() == GyroReadiness::Ready).then(|| Arc::new(WarpMap::identity(2, 2)))
    }
    fn add_observer(&self, f: Arc<dyn Fn() + Send + Sync>) {
        self.observers.lock().unwrap().push(f);
    }
}

fn fake(state: GyroReadiness) -> (Arc<Fake>, GyroHook) {
    let f = Arc::new(Fake { state: Mutex::new(state), observers: Mutex::new(Vec::new()) });
    let hook = GyroHook { maps: Arc::<Fake>::clone(&f), wait: false };
    (f, hook)
}

fn stabilized(n: u128, media: Id, at: i64, dur: i64) -> sq_core_model::Clip {
    let mut c = clip(n, media, 0, at, dur);
    let mut e = ClipEffect::new(Id::from_u128(n + 900), STABILIZE_KIND);
    e.parameters.insert(STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(1.0));
    c.effects.push(e);
    c
}

/// A rig paused on the first frame of one stabilized clip.
fn rig_on_a_stabilized_clip(hook: GyroHook) -> Rig {
    let rig = Rig::new(move |d| d.gyro = Some(hook));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    rig.handle.set_timeline(timeline(vec![vec![stabilized(10, id(1), 0, 2)]]), HashMap::new());
    rig
}

/// The number of the picture on the monitor once an exact one is there (None: nothing within `limit`).
fn shown_within(rig: &Rig, limit: Duration, newer_than: u64) -> Option<u64> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let Some(s) = rig.handle.latest_shown().filter(|s| s.exact && s.generation > newer_than) {
            return Some(s.generation);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

// check-change gyro-3112: Q10a-1 checked how playback goes on after the 10 s give-up. The give-up is gone: a slow analysis
// holds the picture (`tests_gyro::a_slow_analysis_never_shows_the_original`), only a failed one shows the original. The
// next-frame check stays, for the failure.
/// Q10a-1. A clip that cannot be analysed shows its original, and a step to another frame of it shows that frame at once.
#[test]
fn after_a_failure_the_next_frame_of_the_clip_is_shown_without_a_hold() {
    let (_, hook) = fake(GyroReadiness::Failed("No gyro data in this file.".into()));
    let rig = rig_on_a_stabilized_clip(hook);
    let first = shown_within(&rig, Duration::from_secs(5), 0).expect("the original is shown");
    rig.handle.seek(Time::new(5, 25));
    rig.handle.sync();
    let next = shown_within(&rig, Duration::from_secs(3), first);
    let holding = rig.handle.query(|e| e.gyro_waiting()).unwrap_or(false);
    assert!(next.is_some() && !holding, "the picture is held after the failure (holding: {holding})");
}

// check-change Q10a-2: the ignore attribute removed (e0bec5437), the fix landed; the check runs now.
/// Q10a-2. Paused on a frame that was shown unwarped (no data): when the data arrives, the frame is drawn again.
#[test]
fn a_frame_shown_unwarped_is_drawn_again_when_the_gyro_data_arrives() {
    let (f, hook) = fake(GyroReadiness::Failed("x".into()));
    let rig = rig_on_a_stabilized_clip(hook);
    let first = shown_within(&rig, Duration::from_secs(5), 0).expect("the original is shown");
    rig.handle.sync();
    *f.state.lock().unwrap() = GyroReadiness::Ready;
    for o in f.observers.lock().unwrap().clone() {
        o();
    }
    let again = shown_within(&rig, Duration::from_secs(3), first);
    assert!(again.is_some(), "the monitor keeps the unstabilized picture although the data is ready");
}
