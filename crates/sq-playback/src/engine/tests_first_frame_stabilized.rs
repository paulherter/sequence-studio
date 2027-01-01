// SPDX-License-Identifier: GPL-3.0-or-later
//! CI guard: the first presented frame of a stabilized clip is never the unwarped one. While the data loads the monitor
//! keeps its last picture; when the data arrives the frame is drawn at once.

use super::handle::GyroHook;
use super::testkit::{Rig, clip, id, timeline};
use sq_core_masks::stabilize_effect::{GyroflowOptions, STABILIZE_KIND, STABILIZE_METHOD_KEY};
use sq_core_model::{AnimatedProperty, ClipEffect};
use sq_core_time::Id;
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

#[test]
fn the_first_presented_frame_waits_for_the_stabilizer_data_and_shows_at_once_when_it_arrives() {
    let f = Arc::new(Fake { state: Mutex::new(GyroReadiness::Loading), observers: Mutex::new(Vec::new()) });
    let hook = GyroHook { maps: Arc::<Fake>::clone(&f), wait: false };
    let rig = Rig::new(move |d| d.gyro = Some(hook));
    rig.opener.add("a.mov", 50, Duration::from_millis(1));
    rig.media(&[(id(1), "a.mov")]);
    let mut c = clip(10, id(1), 0, 0, 2);
    let mut e = ClipEffect::new(Id::from_u128(910), STABILIZE_KIND);
    e.parameters.insert(STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(1.0));
    c.effects.push(e);
    rig.handle.set_timeline(timeline(vec![vec![c]]), HashMap::new());
    rig.wait("the gate holds the frame", |e| e.gyro_waiting());
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        rig.handle.latest_shown().is_none_or(|s| !s.exact),
        "an unstabilized picture was presented while the data loaded"
    );
    *f.state.lock().unwrap() = GyroReadiness::Ready;
    for o in f.observers.lock().unwrap().clone() {
        o();
    }
    let end = Instant::now() + Duration::from_secs(3);
    while rig.handle.latest_shown().is_none_or(|s| !s.exact) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rig.handle.latest_shown().is_some_and(|s| s.exact), "no frame shown once the data was ready");
}
