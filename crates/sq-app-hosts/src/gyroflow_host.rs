//! Gyroflow in the app: one engine per process shared by the Program monitor, the export and the Inspector, and the
//! Inspector's hooks (`gyroflow_state_of`, `gyroflow_block_of`, Analyze, Cancel). Swift: `EditorSession+Gyroflow`.

use sq_analysis::analysis_cache_location::AnalysisCacheLocation;
use sq_analysis::gyro_analysis_state::GyroAnalysisState;
use sq_core_masks::stabilize_effect::{ClipEffectStabilizeExt, ClipStabilizeExt, GyroflowOptions, StabilizerMethod};
use sq_core_model::{Clip, ClipEffect, CowVec, MediaRef, Project, Timeline};
use sq_core_time::Id;
use sq_editor_session::SessionMediaResolving;
use sq_gyroflow::{GyroEngine, GyroState};
use sq_inspector_ui::ec::effect_controls_model::core::EffectControlsModel;
use sq_playback::engine::handle::GyroHook;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// The file of a media id.
pub type PathOf = Arc<dyn Fn(Id) -> Option<String> + Send + Sync>;

static ENGINE: OnceLock<Arc<GyroEngine>> = OnceLock::new();

/// The engine every part of the app shares (analyses and warp maps are cached in it, so a clip analyzed in the
/// Inspector is ready for playback and export).
pub fn shared_engine() -> Arc<GyroEngine> {
    Arc::clone(ENGINE.get_or_init(|| {
        // In the cache folder of the settings, like the other analyses.
        let folder = || {
            AnalysisCacheLocation::directory("Gyroflow", || AnalysisCacheLocation::legacy_bundle_directory("Gyroflow"))
        };
        Arc::new(GyroEngine::with_folder(folder))
    }))
}

/// What `EngineDeps::gyro` takes. Export waits for each clip's analysis (`wait`), playback shows the clip unwarped until
/// the engine's observer redraws.
/// The app ends normally: the finished analyses reach the disk. Returns at once when nothing is open (the usual case), after
/// two seconds at most.
pub fn finish_storing() {
    if let Some(e) = ENGINE.get() {
        e.finish_storing(std::time::Duration::from_secs(2));
    }
}

pub fn hook(wait: bool) -> GyroHook {
    GyroHook { maps: shared_engine(), wait }
}

/// The paths of the session's media.
pub fn path_of(media: &Arc<dyn SessionMediaResolving>) -> PathOf {
    let media = Arc::clone(media);
    Arc::new(move |id| media.file_path(id).map(|p| p.to_string_lossy().into_owned()))
}

/// The engine's state as the Analyze row shows it.
pub fn analysis_state(s: GyroState) -> GyroAnalysisState {
    match s {
        GyroState::Idle => GyroAnalysisState::Idle,
        GyroState::Analysing(p) => GyroAnalysisState::Analysing(p),
        GyroState::Ready => GyroAnalysisState::Ready,
        GyroState::Failed(why) => GyroAnalysisState::Failed(why),
    }
}

/// The first Gyroflow Stabilizer of a clip.
pub fn gyro_effect(clip: &Clip) -> Option<&ClipEffect> {
    clip.effects
        .iter()
        .find(|e| e.kind == ClipEffect::STABILIZE_KIND && e.stabilize_method() == StabilizerMethod::Gyroflow)
}

/// The Inspector's side of the engine.
pub struct GyroflowLink {
    engine: Arc<GyroEngine>,
    /// Set by the engine's observer (any thread): the Analyze row reads the state again.
    moved: Arc<AtomicBool>,
    installed: bool,
    /// The sequences and media the engine was last told about (`keep_project`).
    kept: Option<(CowVec<Timeline>, CowVec<MediaRef>)>,
}

/// Every (file, options) pair of the project's stabilized clips: all sequences, each pair once.
pub fn project_pairs(project: &Project, paths: &PathOf) -> Vec<(String, GyroflowOptions)> {
    let mut pairs: Vec<(String, GyroflowOptions)> = Vec::new();
    let clips = project.timelines.iter().flat_map(|t| t.tracks.iter()).flat_map(|t| t.clips().iter());
    for (media, o) in clips.filter_map(|c| c.gyroflow_options().map(|o| (c.media, o))) {
        if let Some(path) = paths(media)
            && !pairs.iter().any(|(p, have)| *p == path && *have == o)
        {
            pairs.push((path, o));
        }
    }
    pairs
}

impl GyroflowLink {
    pub fn new(engine: Arc<GyroEngine>) -> GyroflowLink {
        let moved = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&moved);
        engine.analyses().add_observer(Arc::new(move || flag.store(true, Ordering::Release)));
        GyroflowLink { engine, moved, installed: false, kept: None }
    }

    /// Fills the model's hooks once, and bumps its revision when an analysis moved on.
    pub fn sync(&mut self, model: &mut EffectControlsModel, paths: &PathOf) {
        if !self.installed {
            self.installed = true;
            let (engine, p) = (Arc::clone(&self.engine), Arc::clone(paths));
            model.stabilize_hooks.gyroflow_state_of = Some(Box::new(move |c, o| match p(c.media) {
                Some(path) => analysis_state(engine.analyses().state(&path, o)),
                None => GyroAnalysisState::Idle,
            }));
            let p = Arc::clone(paths);
            model.stabilize_hooks.gyroflow_block_of =
                Some(Box::new(move |c| p(c.media).is_none().then(|| "The clip's file is not available.".to_string())));
        }
        if self.moved.swap(false, Ordering::AcqRel) {
            model.bump_gyroflow_revision();
        }
    }

    /// Tells the engine what the whole project uses, so nothing of it is analysed twice (a sequence change dropped the other
    /// sequences' analyses). Cheap when nothing changed: the project's lists are compared by identity.
    pub fn keep_project(&mut self, project: &Project, paths: &PathOf) {
        if self.kept.as_ref().is_some_and(|(t, m)| t.ptr_eq(&project.timelines) && m.ptr_eq(&project.media)) {
            return;
        }
        self.kept = Some((project.timelines.clone(), project.media.clone()));
        self.engine.analyses().keep_project(&project_pairs(project, paths));
    }

    /// Analyze on a Gyroflow row: starts (or, after a failure, restarts) the analysis. False = not a Gyroflow clip.
    pub fn analyze(&self, clip: &Clip, paths: &PathOf) -> bool {
        let (Some(e), Some(path)) = (gyro_effect(clip), paths(clip.media)) else { return false };
        self.engine.analyses().prepare(&path, &GyroflowOptions::from_effect(e));
        true
    }

    /// Cancel on a running Gyroflow row.
    pub fn cancel(&self, clip: &Clip, options: &GyroflowOptions, paths: &PathOf) {
        if let Some(path) = paths(clip.media) {
            self.engine.analyses().cancel(&path, options);
        }
    }
}

#[cfg(test)]
mod tests;
