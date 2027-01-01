// SPDX-License-Identifier: GPL-3.0-or-later
//! A stabilized layer is never composed unwarped: until its clip's gyro data is there the last picture stays.
//! The analysis itself starts when the timeline or media arrive (`prepare_gyro`), so the wait is normally zero.

use super::handle::GyroHook;
use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_render::program::{GyroReadiness, WarpMap};
use std::sync::Arc;
use std::time::Duration;

use sq_core_masks::stabilize_effect::ClipStabilizeExt;
use sq_core_model::Timeline;
use sq_core_time::Id;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// The first 0.5 s of a wait is the allowed pre-roll; it is measured (never slept), so the render loop keeps running.
pub const GYRO_FIRST_WAIT: Duration = Duration::from_millis(500);
/// After its last move a dragged slider's older smoothing stands in for this long at most.
pub const DRAG_STAND_IN: Duration = Duration::from_secs(1);

/// What the compositor does before it draws a stabilized layer.
#[derive(Debug, PartialEq)]
pub enum GyroGate {
    /// Compose now with the layer's own smoothing.
    Go,
    /// The clip's slider is being dragged and its new smoothing is not there yet: compose with the smoothing of these
    /// options, the last one of the same clip that was shown, and draw again when the new one is ready.
    StandIn(GyroflowOptions),
    /// The data is still loading: draw nothing new, the playhead and the clock hold, the engine's observer (or the next
    /// tick) looks again. The gate never sleeps, and it never gives up: a slow analysis does not show the original.
    Wait,
    /// No data will come (the clip cannot be analysed, or the user canceled it): compose with the original, report `why`.
    Failed(String),
}

/// One stabilized clip on the monitor.
struct Shown {
    path: String,
    /// The options asked for last, and when they changed while the clip was on the monitor (None = never).
    asked: GyroflowOptions,
    changed: Option<Instant>,
    /// The options and analysis generation of the last smoothing composed.
    good: Option<(GyroflowOptions, u64)>,
    /// Since when its data is waited for.
    waiting: Option<(u64, Instant)>,
}

/// The stabilized clips on the monitor: how long each has been waited for, and what was shown of it last. A replaced
/// analysis (Analyze Again after a failure) is a new generation and starts its wait from zero.
#[derive(Default)]
pub struct GyroWatch {
    clips: Mutex<HashMap<Id, Shown>>,
}

impl GyroWatch {
    /// How long this clip's data has been waited for (None = not waiting).
    pub fn waited(&self, clip: Id) -> Option<Duration> {
        self.map().get(&clip).and_then(|s| s.waiting).map(|(_, t)| t.elapsed())
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Id, Shown>> {
        self.clips.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Playback: may the layer of `clip` (file `path`) with `o` be composed at `now`? Looks at once, never sleeps: while the
    /// data loads the answer is `Wait`, and the caller asks again next tick.
    pub fn check(&self, hook: &GyroHook, clip: Id, path: &str, o: &GyroflowOptions, now: Instant) -> GyroGate {
        if hook.wait {
            return GyroGate::Go;
        }
        let readiness = hook.maps.readiness(path, o, Duration::ZERO);
        let generation = hook.maps.generation(path, o);
        let mut clips = self.map();
        let new = || Shown { path: path.to_string(), asked: *o, changed: None, good: None, waiting: None };
        let s = clips.entry(clip).or_insert_with(new);
        if s.path != path {
            *s = new();
        }
        if s.asked != *o {
            s.asked = *o;
            s.changed = Some(now);
        }
        match readiness {
            GyroReadiness::Ready => {
                s.waiting = None;
                s.good = Some((*o, generation));
                GyroGate::Go
            }
            GyroReadiness::Failed(why) => {
                s.waiting = None;
                GyroGate::Failed(why)
            }
            GyroReadiness::Loading => {
                if s.waiting.is_none_or(|(g, _)| g != generation) {
                    s.waiting = Some((generation, now));
                }
                let dragged = s.changed.is_some_and(|t| now.saturating_duration_since(t) < DRAG_STAND_IN);
                match s.good {
                    // The generation is asked first: a readiness ask would start an analysis that was dropped.
                    Some((old, g))
                        if dragged
                            && hook.maps.generation(path, &old) == g
                            && hook.maps.readiness(path, &old, Duration::ZERO) == GyroReadiness::Ready =>
                    {
                        GyroGate::StandIn(old)
                    }
                    _ => GyroGate::Wait,
                }
            }
        }
    }

    /// Forgets every clip that is not on the monitor any more: coming back to it is a first look, never a drag.
    pub fn retain_shown(&self, shown: &[Id]) {
        self.map().retain(|k, _| shown.contains(k));
    }
}

/// The media and options of every stabilized clip of these timelines (the top sequence and the nested ones).
pub fn stabilized_media<'a>(timelines: impl IntoIterator<Item = &'a Timeline>) -> Vec<(Id, GyroflowOptions)> {
    timelines
        .into_iter()
        .flat_map(|t| t.tracks.iter().flat_map(|tr| tr.clips().iter()))
        .filter_map(|c| c.gyroflow_options().map(|o| (c.media, o)))
        .collect()
}

/// What a stabilized layer shows once the gate let it through. Export (`hook.wait`) blocks inside `map`.
#[derive(Debug, PartialEq)]
pub enum GyroOutcome {
    /// Warp with this map.
    Warped(Arc<WarpMap>),
    /// No map (the analysis failed or was canceled): the original shows.
    Original,
}

/// The map of one frame of a stabilized layer (looks at once; waiting is the gate's job).
pub fn gyro_outcome(hook: &GyroHook, path: &str, o: &GyroflowOptions, ts_us: i64) -> GyroOutcome {
    if !hook.wait && hook.maps.readiness(path, o, Duration::ZERO) != GyroReadiness::Ready {
        return GyroOutcome::Original;
    }
    hook.maps.map(path, o, ts_us, hook.wait).map_or(GyroOutcome::Original, GyroOutcome::Warped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sq_core_masks::stabilize_effect::{STABILIZE_KIND, STABILIZE_METHOD_KEY};
    use sq_core_model::AnimatedProperty;
    use sq_core_model::{ClipEffect, Track, TrackKind};
    use sq_render::program::GyroMaps;

    struct Fake(Mutex<GyroReadiness>, Mutex<u64>);
    impl GyroMaps for Fake {
        fn map(&self, _: &str, _: &GyroflowOptions, _: i64, _: bool) -> Option<Arc<WarpMap>> {
            (*self.0.lock().unwrap() == GyroReadiness::Ready).then(|| Arc::new(WarpMap::identity(2, 2)))
        }
        fn readiness(&self, _: &str, _: &GyroflowOptions, _: Duration) -> GyroReadiness {
            self.0.lock().unwrap().clone()
        }
        fn add_observer(&self, _: Arc<dyn Fn() + Send + Sync>) {}
        fn generation(&self, _: &str, _: &GyroflowOptions) -> u64 {
            *self.1.lock().unwrap()
        }
    }

    fn hook(r: GyroReadiness) -> (GyroHook, Arc<Fake>) {
        let f = Arc::new(Fake(Mutex::new(r), Mutex::new(1)));
        (GyroHook { maps: Arc::<Fake>::clone(&f), wait: false }, f)
    }

    const CLIP: Id = Id::from_u128(1);

    fn opts(smoothness: f64) -> GyroflowOptions {
        GyroflowOptions { smoothness, ..GyroflowOptions::default() }
    }

    #[test]
    fn a_ready_clip_is_warped_from_its_first_frame() {
        let (h, _) = hook(GyroReadiness::Ready);
        let w = GyroWatch::default();
        assert_eq!(w.check(&h, CLIP, "/a", &opts(50.0), Instant::now()), GyroGate::Go);
        assert!(matches!(gyro_outcome(&h, "/a", &opts(50.0), 0), GyroOutcome::Warped(_)));
    }

    // check-change gyro-3112: the give-up after 10 s is gone (it showed the original, then jumped); the check now asks an
    // hour later too.
    #[test]
    fn a_loading_clip_holds_the_frame_until_ready_however_long_and_never_draws_unwarped() {
        let (h, f) = hook(GyroReadiness::Loading);
        let w = GyroWatch::default();
        let (o, now) = (opts(50.0), Instant::now());
        for later in [0, 1, 11, 3600] {
            assert_eq!(w.check(&h, CLIP, "/a", &o, now + Duration::from_secs(later)), GyroGate::Wait, "{later} s");
        }
        *f.0.lock().unwrap() = GyroReadiness::Ready;
        assert_eq!(w.check(&h, CLIP, "/a", &o, now), GyroGate::Go);
    }

    #[test]
    fn a_failure_shows_the_original_with_a_reason() {
        let (h, _) = hook(GyroReadiness::Failed("x".into()));
        let s = GyroWatch::default().check(&h, CLIP, "/a", &opts(50.0), Instant::now());
        assert_eq!(s, GyroGate::Failed("x".into()));
        assert_eq!(gyro_outcome(&h, "/a", &opts(50.0), 0), GyroOutcome::Original);
    }

    #[test]
    fn a_wait_is_per_analysis_generation_and_forgotten_when_the_clip_leaves_the_monitor() {
        let (h, f) = hook(GyroReadiness::Loading);
        let w = GyroWatch::default();
        let (o, now) = (opts(50.0), Instant::now());
        let before = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        assert_eq!(w.check(&h, CLIP, "/a", &o, before), GyroGate::Wait);
        assert!(w.waited(CLIP).is_some_and(|t| t >= now - before));
        // Analyze Again: a new generation starts from zero.
        *f.1.lock().unwrap() = 2;
        assert_eq!(w.check(&h, CLIP, "/a", &o, now), GyroGate::Wait);
        assert!(w.waited(CLIP).is_some_and(|t| t < Duration::from_secs(5)));
        w.retain_shown(&[CLIP]);
        assert!(w.waited(CLIP).is_some());
        w.retain_shown(&[]);
        assert!(w.waited(CLIP).is_none());
        // A failure ends the wait too (Analyze Again later waits afresh).
        *f.0.lock().unwrap() = GyroReadiness::Failed("x".into());
        assert!(matches!(w.check(&h, CLIP, "/a", &o, now), GyroGate::Failed(_)));
        assert!(w.waited(CLIP).is_none());
    }

    /// Only the listed smoothness values are ready.
    struct PerOption(Mutex<Vec<f64>>);
    impl GyroMaps for PerOption {
        fn map(&self, _: &str, _: &GyroflowOptions, _: i64, _: bool) -> Option<Arc<WarpMap>> {
            None
        }
        fn readiness(&self, _: &str, o: &GyroflowOptions, _: Duration) -> GyroReadiness {
            if self.0.lock().unwrap().contains(&o.smoothness) { GyroReadiness::Ready } else { GyroReadiness::Loading }
        }
        fn add_observer(&self, _: Arc<dyn Fn() + Send + Sync>) {}
    }

    #[test]
    fn an_older_smoothing_stands_in_only_while_the_same_clips_slider_is_dragged() {
        let f = Arc::new(PerOption(Mutex::new(vec![50.0])));
        let h = GyroHook { maps: Arc::<PerOption>::clone(&f), wait: false };
        let w = GyroWatch::default();
        let now = Instant::now();
        let at = |ms: u64| now + Duration::from_millis(ms);
        assert_eq!(w.check(&h, CLIP, "/a", &opts(50.0), at(0)), GyroGate::Go);
        // The drag: each value stands in with the one shown before.
        assert_eq!(w.check(&h, CLIP, "/a", &opts(60.0), at(100)), GyroGate::StandIn(opts(50.0)));
        assert_eq!(w.check(&h, CLIP, "/a", &opts(70.0), at(900)), GyroGate::StandIn(opts(50.0)));
        assert_eq!(w.check(&h, CLIP, "/a", &opts(70.0), at(1800)), GyroGate::StandIn(opts(50.0)));
        // The slider rests: the last picture is held.
        assert_eq!(w.check(&h, CLIP, "/a", &opts(70.0), at(1901)), GyroGate::Wait);
        // Another clip of the same file with its own settings never borrows this one's smoothing.
        assert_eq!(w.check(&h, Id::from_u128(2), "/a", &opts(80.0), at(100)), GyroGate::Wait);
        // Changed while it was off the monitor: a first look.
        w.retain_shown(&[]);
        assert_eq!(w.check(&h, CLIP, "/a", &opts(60.0), at(2000)), GyroGate::Wait);
        f.0.lock().unwrap().push(60.0);
        assert_eq!(w.check(&h, CLIP, "/a", &opts(60.0), at(2001)), GyroGate::Go);
    }

    fn stabilized(n: u128, media: u128) -> sq_core_model::Clip {
        let mut c = super::super::testkit::clip(n, super::super::testkit::id(media), 0, 0, 2);
        let mut e = ClipEffect::new(Id::from_u128(n + 500), STABILIZE_KIND);
        e.parameters.insert(STABILIZE_METHOD_KEY.into(), AnimatedProperty::new(1.0));
        c.effects.push(e);
        c
    }

    fn timeline_of(clips: Vec<sq_core_model::Clip>) -> Timeline {
        let mut t = Track::new(Id::from_u128(77), TrackKind::Video);
        t.set_clips(clips);
        Timeline::new(Id::from_u128(5), "t", super::super::testkit::format(), vec![t])
    }

    #[test]
    fn clips_of_nested_sequences_are_found_too() {
        let top = timeline_of(vec![stabilized(1, 10)]);
        let nested = timeline_of(vec![
            stabilized(2, 20),
            super::super::testkit::clip(3, super::super::testkit::id(30), 0, 0, 2),
        ]);
        let found: Vec<Id> = stabilized_media([&top, &nested]).into_iter().map(|(m, _)| m).collect();
        assert_eq!(found, vec![super::super::testkit::id(10), super::super::testkit::id(20)]);
    }
}
