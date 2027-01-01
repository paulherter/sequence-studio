// SPDX-License-Identifier: GPL-3.0-or-later
//! The warp maps of frames: a bounded cache and the one thread that fills it for playback. The render thread only looks
//! (a map took 440 ms there when a clip cut in, and a few ms on every frame that was not prefetched).

use parking_lot::{Condvar, Mutex};
use sq_render::program::WarpMap;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// (path, option bits, frame time, analysis generation): a map built from an older analysis is never found by a newer one.
pub(crate) type MapKey = (String, [u64; 7], i64, u64);
/// The analysis a map belongs to: its key without the frame time.
type Analysis = (String, [u64; 7], u64);
type Observer = Arc<dyn Fn() + Send + Sync>;
type Compute = Box<dyn Fn() -> Option<WarpMap> + Send>;

/// Maps kept: the second ahead of the playhead (at most 48, `sq-playback`), what is on screen and the next cuts. A map is
/// 480x270x16 bytes = 2 MB.
const MAP_CAPACITY: usize = 64;
/// An ask nobody repeated for this long while newer ones came is dropped: the playhead is elsewhere.
const URGENT_LIFE: Duration = Duration::from_millis(250);
const AHEAD_LIFE: Duration = Duration::from_millis(500);
/// A frame whose map failed this often is not computed again under the same analysis.
const TRIES: u32 = 2;

struct Job {
    key: MapKey,
    asked: Instant,
    compute: Compute,
}

#[derive(Default)]
struct State {
    /// Least recently used first.
    maps: Vec<(MapKey, Arc<WarpMap>)>,
    /// Frames the monitor waits for, frames it shows next, analyses whose first map builds the GPU pipelines.
    urgent: VecDeque<Job>,
    ahead: VecDeque<Job>,
    first: VecDeque<Job>,
    running: Option<MapKey>,
    failed: HashMap<MapKey, u32>,
    /// Analyses that gave no map at all for a frame and have no other one to stand in.
    broken: HashSet<Analysis>,
    late: u64,
    started: bool,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    observers: Mutex<Vec<Observer>>,
}

/// What a look for a frame's map found.
pub(crate) enum Found {
    Map(Arc<WarpMap>),
    /// It is being computed; the observers run when it is there.
    Coming,
    /// It cannot be computed, and the analysis has no other map.
    Never,
}

pub(crate) struct FrameMaps(Arc<Shared>);

fn analysis(k: &MapKey) -> Analysis {
    (k.0.clone(), k.1, k.3)
}

impl State {
    fn touch(&mut self, key: &MapKey) -> Option<Arc<WarpMap>> {
        let i = self.maps.iter().position(|(k, _)| k == key)?;
        let e = self.maps.remove(i);
        let m = Arc::clone(&e.1);
        self.maps.push(e);
        Some(m)
    }

    fn store(&mut self, key: MapKey, m: Arc<WarpMap>) {
        self.broken.remove(&analysis(&key));
        self.failed.remove(&key);
        self.maps.retain(|(k, _)| *k != key);
        self.maps.push((key, m));
        let over = self.maps.len().saturating_sub(MAP_CAPACITY);
        self.maps.drain(..over);
    }

    /// The map of the same analysis nearest in time.
    fn nearest(&self, key: &MapKey) -> Option<Arc<WarpMap>> {
        let same = self.maps.iter().filter(|(k, _)| k.0 == key.0 && k.1 == key.1 && k.3 == key.3);
        same.min_by_key(|(k, _)| k.2.abs_diff(key.2)).map(|(_, m)| Arc::clone(m))
    }

    fn given_up(&self, key: &MapKey) -> bool {
        self.failed.get(key).is_some_and(|n| *n >= TRIES)
    }

    /// The next job, and whether its map is kept (a pipeline warm-up's is not).
    fn next(&mut self) -> Option<(Job, bool)> {
        if let Some(j) = fresh(&mut self.urgent, URGENT_LIFE).or_else(|| fresh(&mut self.ahead, AHEAD_LIFE)) {
            return Some((j, true));
        }
        self.first.pop_front().map(|j| (j, false))
    }
}

/// The oldest job of `queue` that is still asked for.
fn fresh(queue: &mut VecDeque<Job>, life: Duration) -> Option<Job> {
    let newest = queue.iter().map(|j| j.asked).max()?;
    queue.retain(|j| newest.duration_since(j.asked) <= life);
    queue.pop_front()
}

impl FrameMaps {
    pub(crate) fn new() -> FrameMaps {
        FrameMaps(Arc::new(Shared::default()))
    }

    /// `f` runs on the map thread when a frame the monitor waited for has its map (or will never have one).
    pub(crate) fn add_observer(&self, f: Observer) {
        self.0.observers.lock().push(f);
    }

    /// Frames playback asked for whose map was not there yet.
    pub(crate) fn late(&self) -> u64 {
        self.0.state.lock().late
    }

    pub(crate) fn cached(&self, key: &MapKey) -> Option<Arc<WarpMap>> {
        self.0.state.lock().touch(key)
    }

    pub(crate) fn store(&self, key: MapKey, m: Arc<WarpMap>) {
        self.0.state.lock().store(key, m);
    }

    /// No frame of this analysis could be computed.
    pub(crate) fn is_broken(&self, path: &str, bits: [u64; 7], generation: u64) -> bool {
        let s = self.0.state.lock();
        !s.broken.is_empty() && s.broken.contains(&(path.to_string(), bits, generation))
    }

    /// The map the monitor needs now. Never computes on the calling thread.
    pub(crate) fn look(&self, key: &MapKey, compute: impl Fn() -> Option<WarpMap> + Send + 'static) -> Found {
        let mut s = self.0.state.lock();
        if let Some(m) = s.touch(key) {
            return Found::Map(m);
        }
        if s.given_up(key) {
            let Some(m) = s.nearest(key) else {
                s.broken.insert(analysis(key));
                return Found::Never;
            };
            return Found::Map(m);
        }
        let now = Instant::now();
        if let Some(j) = s.urgent.iter_mut().find(|j| j.key == *key) {
            j.asked = now;
            return Found::Coming;
        }
        if s.running.as_ref() == Some(key) {
            return Found::Coming;
        }
        s.ahead.retain(|j| j.key != *key);
        s.urgent.push_back(Job { key: key.clone(), asked: now, compute: Box::new(compute) });
        s.late += 1;
        self.wake(s);
        Found::Coming
    }

    /// The map of a frame that is shown soon.
    pub(crate) fn ahead(&self, key: MapKey, compute: impl Fn() -> Option<WarpMap> + Send + 'static) {
        let mut s = self.0.state.lock();
        if s.touch(&key).is_some() || s.given_up(&key) || s.running.as_ref() == Some(&key) {
            return;
        }
        let now = Instant::now();
        let queued = s.urgent.iter().any(|j| j.key == key);
        if let Some(j) = s.ahead.iter_mut().find(|j| j.key == key) {
            j.asked = now;
        } else if !queued {
            s.ahead.push_back(Job { key, asked: now, compute: Box::new(compute) });
            self.wake(s);
        }
    }

    /// One map of an analysis in idle time: it builds the GPU pipelines, which its first shown frame would wait for.
    pub(crate) fn first(&self, key: MapKey, compute: impl Fn() -> Option<WarpMap> + Send + 'static) {
        let mut s = self.0.state.lock();
        s.first.push_back(Job { key, asked: Instant::now(), compute: Box::new(compute) });
        self.wake(s);
    }

    fn wake(&self, mut s: parking_lot::MutexGuard<'_, State>) {
        if !s.started {
            let shared = Arc::clone(&self.0);
            s.started = std::thread::Builder::new().name("sq-gyro-maps".into()).spawn(move || run(&shared)).is_ok();
        }
        drop(s);
        self.0.wake.notify_one();
    }

    #[cfg(test)]
    fn wait_idle(&self) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = self.0.state.lock();
            if s.urgent.is_empty() && s.ahead.is_empty() && s.first.is_empty() && s.running.is_none() {
                return;
            }
            drop(s);
            assert!(Instant::now() < end, "the map thread does not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for FrameMaps {
    fn drop(&mut self) {
        self.0.state.lock().stop = true;
        self.0.wake.notify_all();
    }
}

fn run(shared: &Shared) {
    sq_os::thread::set_current_thread_role(sq_os::thread::Role::Decode);
    loop {
        let (job, keep) = {
            let mut s = shared.state.lock();
            loop {
                if s.stop {
                    return;
                }
                if let Some(j) = s.next() {
                    s.running = Some(j.0.key.clone());
                    break j;
                }
                shared.wake.wait(&mut s);
            }
        };
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&job.compute)).ok().flatten();
        {
            let mut s = shared.state.lock();
            s.running = None;
            match made {
                Some(m) if keep => s.store(job.key, Arc::new(m)),
                None if keep => *s.failed.entry(job.key).or_insert(0) += 1,
                _ => {}
            }
        }
        // Also for an ahead map: the monitor may have started to wait for it while it ran.
        if keep {
            let observers: Vec<_> = shared.observers.lock().clone();
            for f in observers {
                f();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn key(ts: i64, generation: u64) -> MapKey {
        ("/a.mp4".into(), [0; 7], ts, generation)
    }

    fn map(tag: u32) -> WarpMap {
        WarpMap { width: tag, height: 1, texels: vec![] }
    }

    fn width(f: &Found) -> Option<u32> {
        if let Found::Map(m) = f { Some(m.width) } else { None }
    }

    #[test]
    fn a_missing_map_is_computed_on_the_map_thread_and_the_observer_runs() {
        let maps = FrameMaps::new();
        let (told, t) = (Arc::new(AtomicUsize::new(0)), std::thread::current().id());
        let n = Arc::clone(&told);
        maps.add_observer(Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
        }));
        let compute = move || {
            assert_ne!(std::thread::current().id(), t, "computed on the asking thread");
            Some(map(7))
        };
        assert!(matches!(maps.look(&key(5, 1), compute), Found::Coming));
        let end = Instant::now() + Duration::from_secs(5);
        while told.load(Ordering::SeqCst) == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(width(&maps.look(&key(5, 1), || None)), Some(7));
        assert_eq!(maps.late(), 1);
    }

    // check-change gyro-3112: a job whose map panics or is empty is tried twice now, then never again under its analysis
    // (it was once); the old tests of `start_job` moved here with it.
    #[test]
    fn a_failing_map_is_tried_twice_then_the_nearest_of_the_same_analysis_stands_in() {
        let maps = FrameMaps::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let look = |generation: u64, panics: bool| {
            let n = Arc::clone(&runs);
            let f = maps.look(&key(5, generation), move || {
                n.fetch_add(1, Ordering::SeqCst);
                assert!(!panics, "warp failed");
                None
            });
            maps.wait_idle();
            f
        };
        assert!(matches!(look(1, true), Found::Coming));
        assert!(matches!(look(1, false), Found::Coming));
        assert!(matches!(look(1, false), Found::Never));
        assert!(maps.is_broken("/a.mp4", [0; 7], 1));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        // Another frame of the analysis has a map: it is not broken any more, and that map stands in.
        maps.store(key(900, 1), Arc::new(map(9)));
        maps.store(key(40, 1), Arc::new(map(4)));
        maps.store(key(5, 2), Arc::new(map(2)));
        assert!(!maps.is_broken("/a.mp4", [0; 7], 1));
        assert_eq!(width(&look(1, false)), Some(4));
        // A new analysis starts over.
        assert!(matches!(look(3, false), Found::Coming));
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_waited_for_frame_goes_before_the_ahead_ones_and_a_warm_up_last_and_unkept() {
        let maps = FrameMaps::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let job = |tag: u32, ms: u64| {
            let o = Arc::clone(&order);
            move || {
                std::thread::sleep(Duration::from_millis(ms));
                o.lock().push(tag);
                Some(map(tag))
            }
        };
        maps.ahead(key(1, 1), job(1, 50)); // runs while the others queue
        std::thread::sleep(Duration::from_millis(10));
        maps.first(key(9, 1), job(9, 0));
        maps.ahead(key(2, 1), job(2, 0));
        maps.ahead(key(2, 1), job(2, 0)); // once
        let _ = maps.look(&key(3, 1), job(3, 0));
        maps.wait_idle();
        assert_eq!(*order.lock(), vec![1, 3, 2, 9]);
        assert!(maps.cached(&key(2, 1)).is_some() && maps.cached(&key(9, 1)).is_none());
    }

    #[test]
    fn asks_nobody_repeats_are_dropped_when_newer_ones_came() {
        let mut q = VecDeque::new();
        let now = Instant::now();
        for (ts, ms) in [(1, 0), (2, 700), (3, 900)] {
            q.push_back(Job { key: key(ts, 1), asked: now + Duration::from_millis(ms), compute: Box::new(|| None) });
        }
        assert_eq!(fresh(&mut q, AHEAD_LIFE).map(|j| j.key.2), Some(2));
        assert_eq!(fresh(&mut q, AHEAD_LIFE).map(|j| j.key.2), Some(3));
        assert!(fresh(&mut q, AHEAD_LIFE).is_none());
    }

    #[test]
    fn the_cache_is_bounded_and_keeps_what_was_used_last() {
        let maps = FrameMaps::new();
        for ts in 0..MAP_CAPACITY as i64 {
            maps.store(key(ts, 1), Arc::new(map(1)));
        }
        assert!(maps.cached(&key(0, 1)).is_some());
        maps.store(key(1000, 1), Arc::new(map(1)));
        assert!(maps.cached(&key(0, 1)).is_some(), "used last");
        assert!(maps.cached(&key(1, 1)).is_none(), "the oldest goes");
        assert!(maps.cached(&key(2, 2)).is_none(), "another analysis");
    }
}
