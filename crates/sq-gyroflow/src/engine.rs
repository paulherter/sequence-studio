// SPDX-License-Identifier: GPL-3.0-or-later
// Swift: SQAnalysis GyroflowEngine.swift (`warp`, `map`, `prefetchMap`, `analysisState`, `runningAnalyses`)
//! The engine the render paths and the inspector talk to: analyses per (file, options) on background threads, and the warp
//! maps of frames (`maps.rs`: a cache one thread fills ahead of the playhead). `GyroMaps` is what the compositor needs.

use crate::maps::{Found, FrameMaps, MapKey};
use crate::{GyroAnalyses, GyroState, GyroflowBackend};
use parking_lot::Mutex;
use sq_core_masks::stabilize_effect::GyroflowOptions;
use sq_render::program::{GyroMaps, GyroReadiness, WarpMap};
use std::collections::HashSet;
use std::sync::Arc;

/// The clips playback prepared, and the analysis generations whose first map ran (it builds the GPU pipelines).
#[derive(Default)]
struct FirstMaps {
    asked: Vec<(String, GyroflowOptions)>,
    done: HashSet<u64>,
}

/// One engine per session.
pub struct GyroEngine {
    analyses: Arc<GyroAnalyses<GyroflowBackend>>,
    maps: Arc<FrameMaps>,
    first_maps: Arc<Mutex<FirstMaps>>,
}

impl Default for GyroEngine {
    fn default() -> Self {
        GyroEngine::new()
    }
}

impl GyroEngine {
    /// Without a store on disk.
    pub fn new() -> GyroEngine {
        GyroEngine::with_backend(GyroflowBackend::default())
    }

    /// Finished analyses are kept in `folder` (asked for at every use) and taken from there at the next start.
    pub fn with_folder(folder: impl Fn() -> Option<std::path::PathBuf> + Send + Sync + 'static) -> GyroEngine {
        GyroEngine::with_backend(GyroflowBackend::with_store(crate::store::Store::new(folder)))
    }

    fn with_backend(backend: GyroflowBackend) -> GyroEngine {
        let engine = GyroEngine {
            analyses: Arc::new(GyroAnalyses::new(backend)),
            maps: Arc::new(FrameMaps::new()),
            first_maps: Arc::default(),
        };
        // Weak: the analyses hold this observer.
        let (analyses, maps) = (Arc::downgrade(&engine.analyses), Arc::downgrade(&engine.maps));
        let first = Arc::clone(&engine.first_maps);
        engine.analyses.add_observer(Arc::new(move || {
            if let (Some(a), Some(m)) = (analyses.upgrade(), maps.upgrade()) {
                Self::build_pipelines(&a, &m, &first);
            }
        }));
        engine
    }

    /// The analyses (state, prepare, cancel, observers for the Analyze row and the Jobs list).
    pub fn analyses(&self) -> &Arc<GyroAnalyses<GyroflowBackend>> {
        &self.analyses
    }

    /// The app ends: waits until every finished analysis is on disk, at most `limit`; the rest is dropped without a trace.
    /// The writing itself stays on the analysis threads.
    pub fn finish_storing(&self, limit: std::time::Duration) {
        if let Some(s) = self.analyses.backend().store() {
            s.finish(limit);
        }
    }

    /// How many clips' telemetry this session read from the files.
    pub fn files_read(&self) -> u64 {
        self.analyses.backend().files_read()
    }

    /// How many frames playback had to wait for because their map was not computed ahead.
    pub fn late_maps(&self) -> u64 {
        self.maps.late()
    }

    fn key_of(k: &crate::AnalysisKey, ts: i64, generation: u64) -> MapKey {
        (k.path.clone(), k.options_bits(), ts, generation)
    }

    /// One map of every prepared clip whose analysis just got ready, in the map thread's idle time.
    fn build_pipelines(analyses: &GyroAnalyses<GyroflowBackend>, maps: &FrameMaps, first: &Mutex<FirstMaps>) {
        let asked = first.lock().asked.clone();
        for (path, o) in asked {
            if !matches!(analyses.state(&path, &o), GyroState::Ready) {
                continue;
            }
            let Some((file, generation)) = analyses.get_keyed(&path, &o) else { continue };
            if first.lock().done.insert(generation) {
                let key = Self::key_of(&crate::AnalysisKey::new(&path, &o), 0, generation);
                maps.first(key, move || file.warp_map(0));
            }
        }
    }
}

impl GyroMaps for GyroEngine {
    fn map(&self, path: &str, options: &GyroflowOptions, ts_us: i64, wait: bool) -> Option<Arc<WarpMap>> {
        // Export needs the analysis, also one canceled before; playback leaves a canceled one alone. Only these options' own
        // smoothing is used; whether an older one may stand in while a slider is dragged is the playback gate's decision
        // (it asks with the older options). The generation in the key keeps a map of a replaced analysis from being found.
        let (file, generation) = if wait {
            (self.analyses.wait_ready(path, options)?, self.analyses.generation(path, options))
        } else {
            self.analyses.get_keyed(path, options)?
        };
        let key = Self::key_of(&crate::AnalysisKey::new(path, options), ts_us, generation);
        if !wait {
            return match self.maps.look(&key, move || file.warp_map(ts_us)) {
                Found::Map(m) => Some(m),
                Found::Coming | Found::Never => None,
            };
        }
        if let Some(m) = self.maps.cached(&key) {
            return Some(m);
        }
        let m = Arc::new(file.warp_map(ts_us)?);
        self.maps.store(key, Arc::clone(&m));
        Some(m)
    }

    /// Only a Ready analysis is warmed.
    fn warm(&self, path: &str, options: &GyroflowOptions, ts_us: i64) {
        if !matches!(self.analyses.state(path, options), GyroState::Ready) {
            return;
        }
        if let Some((file, generation)) = self.analyses.get_keyed(path, options) {
            let key = Self::key_of(&crate::AnalysisKey::new(path, options), ts_us, generation);
            self.maps.ahead(key, move || file.warp_map(ts_us));
        }
    }

    fn prepare(&self, path: &str, options: &GyroflowOptions) {
        self.analyses.get(path, options);
        self.first_maps.lock().asked.push((path.to_string(), *options));
        Self::build_pipelines(&self.analyses, &self.maps, &self.first_maps);
    }

    fn prioritize(&self, path: &str, options: &GyroflowOptions) {
        self.analyses.prioritize(path, options);
    }

    fn expect_clips(&self, n: usize) {
        self.analyses.expect_keys(n);
        self.first_maps.lock().asked.clear(); // the clips of the shown sequence follow (`prepare`)
    }

    fn generation(&self, path: &str, options: &GyroflowOptions) -> u64 {
        self.analyses.generation(path, options)
    }

    fn readiness(&self, path: &str, options: &GyroflowOptions, limit: std::time::Duration) -> GyroReadiness {
        match self.analyses.ready_within(path, options, limit) {
            GyroState::Ready => {
                let k = crate::AnalysisKey::new(path, options);
                if self.maps.is_broken(path, k.options_bits(), self.analyses.generation(path, options)) {
                    return GyroReadiness::Failed("Gyroflow could not compute the correction of this picture.".into());
                }
                GyroReadiness::Ready
            }
            GyroState::Failed(why) => GyroReadiness::Failed(why),
            GyroState::Idle | GyroState::Analysing(_) => GyroReadiness::Loading,
        }
    }

    fn add_observer(&self, f: Arc<dyn Fn() + Send + Sync>) {
        self.analyses.add_observer(Arc::clone(&f));
        self.maps.add_observer(f);
    }
}

/// The inspector's state word of a file and options.
pub fn state_of(engine: &GyroEngine, path: &str, options: &GyroflowOptions) -> GyroState {
    engine.analyses.state(path, options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warming_a_file_that_is_not_analyzed_returns_at_once_and_asks_for_nothing() {
        let engine = GyroEngine::new();
        let options = GyroflowOptions::default();
        engine.warm("/nonexistent/clip.mp4", &options, 1_000_000);
        assert!(engine.map("/nonexistent/clip.mp4", &options, 1_000_000, false).is_none());
        assert_eq!(engine.late_maps(), 0);
    }
}
