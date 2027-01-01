//! The one question every export asks before its first frame: is each effect that is switched on ready to be drawn? What is
//! only missing is finished here (the Stabilizer's analyses), what cannot be finished ends the export with the clip's name
//! before a file is written. The sheet, the Edit API and the command line all come through the export's frame source.
//!
//! Not asked, because nothing of them is outstanding when an export starts: proxies (a clip without one is read from its
//! original), captions and titles (drawn with the frame), tracked mask paths and caption texts (written into the project
//! by their own commands).

use crate::analysis_links::stabilization_analyzer::{
    FfmpegStabilizationAnalyzer, StabilizationRequest, analyze_into_store,
};
use crate::analysis_links::stabilization_store::StabilizationStore;
use crate::export_host::ExportSnapshot;
use sq_analysis::stabilization_analyzing::StabilizationAnalyzing;
use sq_core_color::ClipGradeExt;
use sq_core_masks::stabilize_effect::{ClipEffectStabilizeExt, ClipStabilizeExt, GyroflowOptions, StabilizerMethod};
use sq_core_model::{Clip, ClipColor, ClipEffect, LUTRef, Project, Timeline, TrackKind};
use sq_core_time::{Id, RandomIds, Time, TimeRange};
use sq_editor_session::EditorSession;
use sq_export::core::error::{CancelToken, ExportError};
use sq_gyroflow::{GyroEngine, GyroState};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// How often a wait looks at the export's cancel.
const LOOK: Duration = Duration::from_millis(50);

static CACHE: OnceLock<PathBuf> = OnceLock::new();

/// The folder the app keeps its Stabilizer analyses in: an export reads and adds to it, so no clip is measured twice.
pub fn keep_analyses_in(dir: PathBuf) {
    let _ = CACHE.set(dir);
}

/// What the preparation works with; tests put their own analyzer in.
pub struct ReadyDeps<'a> {
    /// The analyzer of one file.
    pub analyzer: &'a (dyn Fn(&Path) -> Box<dyn StabilizationAnalyzing + Send> + Sync),
    /// The Gyroflow engine the frames are warped with.
    pub gyro: &'a GyroEngine,
    /// The LUTs of a grade that cannot be read.
    pub missing_luts: &'a dyn Fn(&ClipColor, Id) -> Vec<LUTRef>,
    /// Finished analyses on disk.
    pub cache: Option<&'a Path>,
}

impl<'a> ReadyDeps<'a> {
    /// The app's own.
    pub fn app(gyro: &'a GyroEngine, missing_luts: &'a dyn Fn(&ClipColor, Id) -> Vec<LUTRef>) -> ReadyDeps<'a> {
        ReadyDeps {
            analyzer: &|path| Box::new(FfmpegStabilizationAnalyzer::for_export(path)),
            gyro,
            missing_luts,
            cache: CACHE.get().map(PathBuf::as_path),
        }
    }
}

/// Background work a clip still needs.
enum Work {
    Standard,
    Gyroflow(GyroflowOptions),
}

struct Need {
    timeline: Id,
    clip: Clip,
    path: PathBuf,
    work: Work,
}

/// Makes everything `range` of sequence `id` shows ready. Returns the sequences with the finished analyses written into
/// their clips, or `None` when nothing in the project changes (the export then runs on exactly what it was given).
pub fn make_ready(
    snapshot: &ExportSnapshot,
    id: Id,
    range: TimeRange,
    deps: &ReadyDeps<'_>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f64),
) -> Result<Option<Vec<Timeline>>, ExportError> {
    let mut project = Project::new(Id::from_u128(1), "export", snapshot.media.to_vec(), snapshot.timelines.to_vec());
    let mut needs = Vec::new();
    for (timeline, clip) in shown_clips(&project, id, range) {
        refuse_missing(&clip, deps)?;
        needs.extend(open_work(&project, timeline, clip, deps.gyro));
    }
    let length = |n: &Need| {
        let d = n.clip.duration();
        (d.value() as f64 / d.timescale() as f64).max(0.001)
    };
    let whole: f64 = needs.iter().map(length).sum();
    let (store, mut done, mut changed) = (StabilizationStore::default(), 0.0, false);
    for need in &needs {
        let share = length(need);
        let mut tell = |p: f64| progress((done + share * p.clamp(0.0, 1.0)) / whole);
        tell(0.0);
        match &need.work {
            Work::Gyroflow(o) => wait_for_gyro(need, o, deps.gyro, cancel, &mut tell)?,
            Work::Standard => {
                let planned = stabilize(&project, need, &store, deps, cancel, &mut tell)?;
                let track = project
                    .timelines
                    .iter_mut()
                    .find(|t| t.id == need.timeline)
                    .and_then(|t| t.tracks.iter_mut().find(|t| t.clip(need.clip.id).is_some()));
                if let Some(track) = track {
                    track.replace(planned);
                    changed = true;
                }
            }
        }
        done += share;
        progress(done / whole);
    }
    Ok(changed.then(|| project.timelines.to_vec()))
}

/// The switched-on clips on visible video tracks that `range` of sequence `id` draws, nested sequences included (whole).
fn shown_clips(project: &Project, id: Id, range: TimeRange) -> Vec<(Id, Clip)> {
    let (mut out, mut seen) = (Vec::new(), BTreeSet::from([id]));
    let mut open = vec![(id, Some(range))];
    while let Some((id, range)) = open.pop() {
        let Some(t) = project.timeline(id) else { continue };
        for track in t.tracks.iter().filter(|t| t.kind == TrackKind::Video && t.is_visible) {
            // A transition draws a clip beyond its own ends.
            let reach = track.transitions.iter().map(|x| x.duration).max().unwrap_or(Time::ZERO);
            let near = |c: &Clip| {
                range.is_none_or(|r| {
                    let own = c.timeline();
                    own.start < r.end() + reach && r.start < own.end() + reach
                })
            };
            for clip in track.clips().iter().filter(|c| c.is_enabled && near(c)) {
                if let Some(inner) = clip.sequence
                    && seen.insert(inner)
                {
                    open.push((inner, None));
                }
                out.push((id, clip.clone()));
            }
        }
    }
    out
}

/// What no waiting can make ready.
fn refuse_missing(clip: &Clip, deps: &ReadyDeps<'_>) -> Result<(), ExportError> {
    // The grade at the clip's start and where each ranged Color effect begins: every LUT of the clip, masked grades too.
    let starts = clip.effects.iter().filter(|e| e.enabled).filter_map(|e| e.color_range.map(|r| r.start));
    let missing = std::iter::once(Time::ZERO)
        .chain(starts)
        .find_map(|t| (deps.missing_luts)(&clip.render_color(t, &|_| false), clip.media).into_iter().next());
    if let Some(lut) = missing {
        let name = match lut {
            LUTRef::File { path } => format!("the LUT {path} cannot be read"),
            LUTRef::Embedded { .. } | LUTRef::Automatic => "the LUT in its file cannot be read".to_string(),
        };
        return Err(not_ready(clip, &name));
    }
    Ok(())
}

/// The analysis the clip's Stabilizer still needs. A clip whose file is gone asks for nothing: it has no picture to steady.
fn open_work(project: &Project, timeline: Id, clip: Clip, gyro: &GyroEngine) -> Option<Need> {
    let path = PathBuf::from(&project.media(clip.media)?.path);
    if !clip.can_stabilize() || !path.exists() {
        return None;
    }
    if let Some(o) = clip.gyroflow_options() {
        let ready = gyro.analyses().get(&path.to_string_lossy(), &o).is_some();
        return (!ready).then_some(Need { timeline, clip, path, work: Work::Gyroflow(o) });
    }
    let e = clip.effect_of_kind(ClipEffect::STABILIZE_KIND)?;
    if !e.enabled || e.stabilize_method() != StabilizerMethod::Standard {
        return None;
    }
    let fd = project.timeline(timeline)?.frame_duration();
    let range = EditorSession::stabilize_source_range(&clip, fd)?;
    // One frame has no movement to steady.
    let still = clip.duration() <= fd;
    let open = !still && (!e.stabilize_is_analysed() || e.stabilize_needs_analysis(range, fd));
    open.then_some(Need { timeline, clip, path, work: Work::Standard })
}

/// Measures the clip and returns it with the plan written on it.
fn stabilize(
    project: &Project,
    need: &Need,
    store: &StabilizationStore,
    deps: &ReadyDeps<'_>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f64),
) -> Result<Clip, ExportError> {
    let failed = |why: &str| not_ready(&need.clip, why);
    let timeline = project.timeline(need.timeline).ok_or_else(|| failed("its sequence is gone"))?;
    let range = EditorSession::stabilize_source_range(&need.clip, timeline.frame_duration());
    let (Some(range), Some(size)) = (range, project.picture_size(&need.clip)) else {
        return Err(failed("the Stabilizer cannot analyze it: its picture size is unknown"));
    };
    let request = StabilizationRequest { path: need.path.clone(), range, size };
    measure(&request, store, deps, deps.cache, cancel, progress).map_err(|e| e.named(&need.clip))?;
    let plan = |store: &StabilizationStore| {
        EditorSession::stabilizer_from_analysis(project, timeline, &need.clip, &store.lookup(), &mut RandomIds)
    };
    if let Some(clip) = plan(store) {
        return Ok(clip);
    }
    // An analysis from before Rolling Shutter was measured lacks what the option needs: measure again.
    let fresh = StabilizationStore::default();
    measure(&request, &fresh, deps, None, cancel, progress).map_err(|e| e.named(&need.clip))?;
    plan(&fresh).ok_or_else(|| failed("the Stabilizer found nothing to work with"))
}

enum MeasureError {
    Cancelled,
    Failed(String),
}

impl MeasureError {
    fn named(self, clip: &Clip) -> ExportError {
        match self {
            MeasureError::Cancelled => ExportError::Cancelled,
            MeasureError::Failed(why) => not_ready(clip, &why),
        }
    }
}

/// One analysis on a thread of its own, so a cancel is heard while it opens the file.
fn measure(
    request: &StabilizationRequest,
    store: &StabilizationStore,
    deps: &ReadyDeps<'_>,
    cache: Option<&Path>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f64),
) -> Result<(), MeasureError> {
    let stop = sq_analysis::analysis_turn::CancelToken::new();
    let (tell, told) = channel::<f64>();
    let make = deps.analyzer;
    std::thread::scope(|scope| {
        let token = stop.clone();
        let run = scope.spawn(move || {
            let report = move |p: f64| {
                let _ = tell.send(p); // the receiver outlives the run
            };
            analyze_into_store(&*make(&request.path), request, store, cache, Some(&report), &token)
        });
        loop {
            match told.recv_timeout(LOOK) {
                Ok(p) => progress(p),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if cancel.is_cancelled() {
                stop.cancel();
            }
        }
        let end = run.join().unwrap_or_else(|_| Err("The Stabilizer analysis stopped unexpectedly.".to_string()));
        if cancel.is_cancelled() {
            return Err(MeasureError::Cancelled);
        }
        end.map(|_| ()).map_err(MeasureError::Failed)
    })
}

/// Starts the clip's Gyroflow analysis (again, after a failure or a cancel) and waits for its end.
fn wait_for_gyro(
    need: &Need,
    options: &GyroflowOptions,
    engine: &GyroEngine,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f64),
) -> Result<(), ExportError> {
    let (path, analyses) = (need.path.to_string_lossy(), engine.analyses());
    analyses.prepare(&path, options);
    loop {
        cancel.check()?;
        match analyses.ready_within(&path, options, LOOK) {
            GyroState::Ready => return Ok(()),
            GyroState::Failed(why) => {
                return Err(not_ready(&need.clip, &format!("the Stabilizer (Gyroflow) failed: {why}")));
            }
            GyroState::Analysing(p) => progress(p),
            GyroState::Idle => {}
        }
    }
}

fn not_ready(clip: &Clip, why: &str) -> ExportError {
    ExportError::Other(format!("\u{201c}{}\u{201d} is not ready: {}.", clip.name, why.trim_end_matches('.')))
}

#[cfg(test)]
mod tests;
