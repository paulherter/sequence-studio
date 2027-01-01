// SPDX-License-Identifier: GPL-3.0-or-later
// Swift: Windows/SQWinApp WinProgramEngine.swift (1:1 logic; threads and proxies differ, see the shortcuts)
//! The Program engine. The position comes from the master clock; every video layer at that position is decoded through the
//! media opener on the decode lanes and `ProgramCompositor` draws the frame. State and rules are WinProgramEngine's: a
//! cache of decoded pictures by (media, index, divisor), a `wanted` frame (the keys its pictures need) and a `shown` one,
//! stand-ins while a decode is behind, a clock held until the first picture is up, warm-up while paused, scrub rules.
//!
//! Proxies: the opener offers a proxy per media (`MediaOpener::open_for`); it is opened beside the original and keys
//! with `proxy` read it while scrubbing or playing when `ProxyUse` allows. A paused frame always reads the original.
//! shortcut: a proxy reads on one decoder (no lanes; proxies are intra-only ProRes).
//! shortcut: PNG stills go through the video decoder (alpha via the RGBA path) instead of `PortablePNG`.
//! shortcut: the caption / title look-ahead (`prepareCaptions`, `prepareTitles` on WinCaptionLane) is the raster
//! provider's business; the engine only asks for the rasters of the frame it draws.

use super::activity::{PlayActivity, PlayMark};
use super::caption_plan;
use super::clock_hold::{ClockHold, FIRST_PICTURE_LIMIT, HoldStep, ahead_indices};
use super::display_pacing::{DisplayPacer, PlayStart, PlayStep, loop_wrap, wrapped};
use super::handle::{Command, EngineDeps, Msg, Shared, Shown, Status};
use super::key_strip::{self, KeyStrip, STRIP_DIVISOR, StripOutcome};
use super::lanes::{CancelToken, LanePool};
use super::late_frames::{CUT_GRACE, LateFrames};
use super::look_preview::LookPreview;
use super::media_source::MediaSource;
use super::proxy_picture::{ProxyUse, proxy_read_allowed};
use super::state::{CompositorSlot, EngineState, Event};
use super::stats::{PlayStats, Stage};
use super::types::{Key, MediaRef, Picture, WantGate, Wanted};
use sq_core_audio::caption_handover::CaptionSlotLookup;
use sq_core_color::ColorBypass;
use sq_core_edit::playback::PlaybackRate;
use sq_core_effects::evaluation::layer_occlusion::{LayerOcclusion, Picture as CoverSize};
use sq_core_effects::evaluation::{LayerHooks, LayerRequest, TimelineEvaluation};
use sq_core_model::{ClipColor, ClipTransform, Timeline};
use sq_core_time::{Id, Time, TimeRange};
use sq_frame::sqframe::{DecodeQuality, SQFrameColorSpace};
use sq_gpu::frames::{GpuFrame, PlaneLayout};
use sq_gpu::gpu::timing;
use sq_media::media_opener::MonitorUse;
use sq_media::video_decoding::DecodeScale;
use sq_render::program::{Inputs, LayerSource, ProgramCompositor, ProgramError, RenderOptions, Source};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long the render thread waits for the GPU to finish an earlier frame while playing before it drops the frame. Short, so
/// the thread keeps taking decoded pictures and the clock; the wait is a fence wait, not a spin.
const GPU_WAIT_PLAYING: Duration = Duration::from_millis(8);
/// A decode that failed is not asked again for this long.
const FAILED_RETRY: Duration = Duration::from_secs(3);
/// While playing, a stand-in reaches this many frames.
pub const STAND_IN_REACH: i64 = 90;
/// Sources larger than this (1080p plus a margin) scrub in preview mode.
pub const PREVIEW_PIXELS: i64 = 2_400_000;
/// Paused or scrubbing: the playhead rests, then the cache fills this many frames on each side of it, more in the direction
/// the playhead moved last (decode ahead and behind: a scrub back and forth over a long-GOP file hits the cache).
const FILL_AHEAD: i64 = 16;
const FILL_BEHIND: i64 = 8;
/// Playing backwards: at most this many frames per decode window (see `request_reverse`), and how near the playhead gets
/// to a window's start before the one before it is asked for.
const REVERSE_WINDOW: i64 = 30;
const REVERSE_LEAD: i64 = 10;
/// One fill decode asks for at most this many frames, so the decoder is free for the next playhead position soon.
const FILL_CHUNK: i64 = 8;
/// A lane reads toward a picture that is at most this far past what it decodes.
const LANE_REACH: i64 = 45;
const MAX_LANES: usize = 3;
/// A started play waits this long for the window to name its picture slots, then the display link alone lays the start out.
const FIRST_SLOT_LIMIT: Duration = Duration::from_millis(100);
/// The engine is at most this many frames ahead of the picture in the window (the slot queue, at double speed).
const PAUSE_BACK: i64 = 12;
/// Paused cut-in warm-up passes per resting playhead (open a lane, position it, keep it).
const WARM_CUT_PASSES: u8 = 4;
/// Frames a prefetch decodes past the first visible frame of a clip that is about to cut in. Four (3 ahead) left a cold lane
/// 4 frames of lead: a 4K software decoder needs ~25 ms a frame, so right after the cut the lane could not build a lead and the
/// picture stalled 50-120 ms (a real project, cuts at 9.97 s and 13.4 s). `SQ_PREFETCH_AHEAD=3` restores the old value.
const PREFETCH_AHEAD: i64 = 12;

/// The prefetch lead in frames: `SQ_PREFETCH_AHEAD` (0..=60) or `PREFETCH_AHEAD`.
pub(crate) fn prefetch_ahead() -> i64 {
    static N: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *N.get_or_init(|| prefetch_ahead_from(std::env::var("SQ_PREFETCH_AHEAD").ok().as_deref()))
}

/// `SQ_LEAD_FRAMES=<n>`: the decoded lead per layer for an A/B run (None: the default).
fn lead_frames_env() -> Option<i64> {
    static N: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("SQ_LEAD_FRAMES").ok().and_then(|v| v.trim().parse::<i64>().ok()).map(|n| n.clamp(0, 120))
    })
}

/// `n` lead frames, cut so `layers` layers of `frame` bytes stay under a third of the cache budget (at least 2).
pub(crate) fn lead_cap(n: i64, budget: usize, frame: usize, layers: usize) -> i64 {
    let fit = (budget / 3 / frame.max(1) / layers.max(1)) as i64;
    n.min(fit.max(2))
}

/// `SQ_RASTER_WARM=0` turns the title / shape picture warm-up off (A/B).
fn raster_warm_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SQ_RASTER_WARM").is_none_or(|v| v != "0"))
}

/// How far a cached picture is from what the cache must keep (the trim drops the farthest first): the frames on screen, and the
/// frames of a clip about to cut in (`ahead`, the first visible frame of each plus the `lead` decoded after it). Only the first
/// frame counted before: the lead of a cut-in decoded 3 s ahead was the first to go in a full cache, and the cut met a cold
/// lane (real project, Produktfilm at 21.2 s: 661..672 gone, 800 ms decode, 400 ms gap).
pub(crate) fn trim_distance(wanted: &[Key], ahead: &[Key], lead: i64, k: &Key) -> i64 {
    let near = wanted.iter().filter(|w| w.media == k.media).map(|w| (w.index - k.index).abs());
    let cut_in = ahead
        .iter()
        .filter(|w| w.media == k.media)
        .map(|w| if k.index >= w.index && k.index <= w.index + lead { 0 } else { (w.index - k.index).abs() });
    near.chain(cut_in).min().unwrap_or(i64::MAX / 2)
}

/// A prefetch seeks a lane of its file that is not its own only when playing, when no layer has read it for
/// `STALE_LANE_REFRESHES` refreshes (the playhead's lanes are touched every frame, a warmed lane at every prefetch pass, 10
/// refreshes apart) and when no cut-in the prefetch looks at is reached by it.
pub(crate) fn prefetch_may_take_lane(idle_refreshes: u64, playing: bool, reaches_a_cut_in: bool) -> bool {
    playing && !reaches_a_cut_in && idle_refreshes > STALE_LANE_REFRESHES
}

const STALE_LANE_REFRESHES: u64 = 30;

pub(crate) fn prefetch_ahead_from(env: Option<&str>) -> i64 {
    env.and_then(|v| v.trim().parse::<i64>().ok()).map_or(PREFETCH_AHEAD, |n| n.clamp(0, 60))
}

/// 1, 2 or 4: the divisor a layer's picture needs while playing or scrubbing (`PlaybackLayerDetail`): a layer drawn at half
/// its native size or less on its sequence's canvas is decoded at half, a quarter or less at a quarter. Tilted layers keep
/// Whether `next` shows another clip or a far other place of a file than `prev`: a cut (or a transition start), where the
/// decoders of the new pictures open or seek cold. A same-file jump of more than `CUT_GRACE` frames is a cut too: playback
/// moves a frame or a few per composite, and a longer jump seeks cold (its stand-ins are not a machine too slow).
pub(crate) fn is_cut(prev: &Wanted, next: &Wanted) -> bool {
    next.keys.iter().any(|k| {
        !prev.keys.iter().any(|p| p.media == k.media && p.proxy == k.proxy && (p.index - k.index).abs() <= CUT_GRACE)
    })
}

/// The frame a stand-in shows for `wanted` among the decoded `cached` frames of the file. Scrubbing: the nearest either way.
/// Playing: the nearest frame the playhead has already passed and not older than `floor` (the newest frame of the file drawn
/// since play started), never one ahead of it: frames from before a click or a stand-in older than the picture on screen
/// would show the picture jumping back and forth. `None`: keep the picture on screen.
pub(crate) fn stand_in_index(
    cached: impl Iterator<Item = i64>,
    wanted: i64,
    scrubbing: bool,
    forward: bool,
    floor: Option<i64>,
) -> Option<i64> {
    if scrubbing {
        return cached.min_by_key(|c| (c - wanted).abs());
    }
    let passed = |c: &i64| if forward { *c <= wanted } else { *c >= wanted };
    let not_older = |c: &i64| floor.is_none_or(|f| if forward { *c >= f } else { *c <= f });
    cached.filter(|c| passed(c) && not_older(c)).min_by_key(|c| (c - wanted).abs())
}

/// full detail.
pub fn playback_layer_detail(l: &LayerRequest) -> u32 {
    const MARGIN: f64 = 1.1;
    fn drawn(t: &ClipTransform) -> f64 {
        t.scale.x.abs().max(t.scale.y.abs())
    }
    if l.transform.is_tilted() {
        return 1;
    }
    let mut s = drawn(&l.transform);
    for g in &l.groups {
        if g.transform.is_tilted() {
            return 1;
        }
        s *= drawn(&g.transform);
    }
    if s <= 0.25 * MARGIN {
        4
    } else if s <= 0.5 * MARGIN {
        2
    } else {
        1
    }
}

/// `all` without the `hidden` indices.
fn visible(all: &[LayerRequest], hidden: &BTreeSet<usize>) -> Vec<LayerRequest> {
    all.iter().enumerate().filter(|(i, _)| !hidden.contains(i)).map(|(_, l)| l.clone()).collect()
}

struct Lane {
    source: Arc<MediaSource>,
    /// The last picture asked of it.
    at: Option<i64>,
    /// The last one it decodes.
    to: i64,
    used: u64,
    /// The timeline time of the cut-in this lane was warmed for (the latest one a prefetch key reached it for): the lane is
    /// nobody's to take until the playhead has passed it, also while the sampled look-ahead points skip a short clip.
    hold_until: Option<Time>,
}

impl Lane {
    fn new(source: Arc<MediaSource>, used: u64) -> Lane {
        Lane { source, at: None, to: -1, used, hold_until: None }
    }
    fn reaches(&self, index: i64) -> bool {
        self.at.is_some_and(|at| index >= at && index <= at.max(self.to) + LANE_REACH)
    }
}

/// `drop_idle_lanes`: an extra lane stays when something read it lately, or while the cut-in it was warmed for is still ahead.
/// The playing lane of the same file reaches a near jump first, so the prefetch stopped refreshing the warmed lane and it was closed
/// as idle before the cut (Dreh 26.11: 616 ms seek of a stale lane at 17.0 s).
pub(crate) fn keeps_lane(idle_refreshes: u64, hold_until: Option<Time>, position: Time) -> bool {
    idle_refreshes < 90 || hold_active(hold_until, position)
}

/// A hold counts while its cut is ahead and within the 4 s the prefetch samples ahead of the playhead.
pub(crate) fn hold_active(hold_until: Option<Time>, position: Time) -> bool {
    hold_until.is_some_and(|h| h > position && h - position <= Time::seconds(4))
}

/// Whether a hold survives a re-plan: the cut it was warmed for is still in the plan, or lies beyond what the plan looks at.
pub(crate) fn hold_survives(h: Time, cuts: &[Time], position: Time, plan_ahead: Time) -> bool {
    h - position > plan_ahead || cuts.contains(&h)
}

pub struct ProgramEngine {
    deps: EngineDeps,
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    pool: LanePool,
    stats: Arc<PlayStats>,
    want_gate: Arc<WantGate>,

    timeline: Timeline,
    sequences: HashMap<Id, Timeline>,
    captions: CaptionSlotLookup,
    position: Time,
    state: EngineState,
    quality: DecodeScale,
    /// `PowerPolicy::halves_prefetch`: the look-ahead of the prefetch is half as far.
    prefetch_halved: bool,
    /// The span the host stops or wraps at (None: the whole sequence); the picture never leads out of it.
    play_range: Option<TimeRange>,
    /// Loop: the engine wraps playback inside the play range (or the whole sequence) by itself, both directions.
    loops: bool,
    shows_captions: bool,
    shows_transparency_grid: bool,
    /// Export: the compositor's Present pass writes the picture at this size (GPU scaling), `None` = the sequence size.
    output_size: Option<(u32, u32)>,
    color_bypass: Option<ColorBypass>,
    look_preview: Option<LookPreview>,
    media_paths: HashMap<Id, String>,
    last_error: Option<String>,
    /// Set by the compose of a stabilized layer whose gyro analysis failed (the original shows); `compose` moves it to `last_error`.
    gyro_failed: Mutex<Option<String>>,
    /// A stabilized layer's gate said Wait: nothing new is drawn and the clock stays held until its data is ready.
    gyro_waiting: bool,
    /// Stabilized layers of the picture on the monitor that were not drawn with their own smoothing (failed: the original; a
    /// dragged slider: the older one): (file, options) whose data makes the picture be drawn again.
    gyro_redraw: Vec<(String, sq_core_masks::GyroflowOptions)>,
    gyro_watch: super::gyro_gate::GyroWatch,
    /// The warp maps of the picture about to be drawn: (clip, frame time in the file). The gate collects them, the compositor
    /// takes them.
    gyro_maps: Vec<(Id, i64, Arc<sq_render::program::WarpMap>)>,
    /// Since when a map the monitor needs is missing.
    gyro_map_missing: Option<Instant>,
    /// The source frames of the next second whose maps are asked for ahead.
    gyro_ahead: super::gyro_ahead::GyroAhead,

    sources: HashMap<Id, Arc<MediaSource>>,
    /// The open proxy of a media, beside its original.
    proxy_sources: HashMap<Id, Arc<MediaSource>>,
    proxy_opening: HashSet<Id>,
    /// Media the opener has no proxy for (asked once until `proxies_changed`).
    no_proxy: HashSet<Id>,
    proxy_use: ProxyUse,
    /// Media read from their proxy while playing even at Full quality (software-decoded here; set by the session).
    proxy_playback_media: HashSet<Id>,
    /// The media whose proxy the monitor reads right now (for the one log line per switch).
    proxy_reading: HashSet<Id>,
    opening: HashSet<Id>,
    open_failed: HashMap<Id, String>,
    cancel: HashMap<Id, CancelToken>,
    /// Tokens of the scrub's own preview jobs (a coarser picture than the paused one): `end_scrub` cancels only these, so the
    /// proxy decodes and cut-in warm-ups of the same file go on.
    scrub_cancel: HashMap<Id, CancelToken>,
    lanes: HashMap<Id, Vec<Lane>>,
    lane_opening: HashSet<Id>,
    intra_files: HashMap<Id, bool>,
    refresh_count: u64,
    last_refresh: Instant,

    /// Decoded pictures by key; a window around the playhead.
    cache: HashMap<Key, Picture>,
    cache_bytes: usize,
    cache_generation: u64,
    /// One quarter-size key picture per GOP of idle software 4K clips: the stand-in of a scrub jump (`key_strip.rs`).
    strip: Arc<KeyStrip>,
    frame_cache_bytes: usize,
    in_flight: HashSet<Key>,
    /// The refresh each file was last needed at (wanted, prefetched, in flight or held for a cut-in): `close_idle_media`.
    needed_at: HashMap<Id, Duration>,
    /// Playback time that has passed (wall clock while playing, paused time not counted) and the last tick of it: the clock of `needed_at`.
    idle_clock: (Duration, Option<Instant>),
    idle_checked: Duration,
    failed_keys: HashMap<Key, Instant>,
    play_divisors: HashMap<Id, u32>,
    prefetch_countdown: i32,
    prefetch_keys: Vec<Key>,
    /// Where on the timeline each key of the last `cut_in_keys` call shows up (a sample time at or after its cut).
    cut_in_times: HashMap<Key, Time>,
    /// The keys of this refresh whose source frames fall while the timeline plays on (a reversed clip).
    reads_backward: HashSet<Key>,

    wanted: Option<Wanted>,
    shown: Option<Wanted>,
    shown_exact: bool,
    /// The Program monitor's picture size in pixels (the host sends it); playing composes at this size when smaller.
    view_px: Option<(u32, u32)>,
    /// The shown picture was composed below the sequence size (a paused picture must be drawn again at full size).
    shown_scaled: bool,
    shown_lag: i64,
    wanted_requests: Vec<LayerRequest>,
    /// Every layer at the playhead; `wanted_requests` are these without the `hidden` ones (indices).
    all_requests: Vec<LayerRequest>,
    hidden: BTreeSet<usize>,
    /// `compose` is inside the refresh it asked for because the hidden layers changed.
    replanning: bool,
    /// Whether the pictures of a file (its proxy: true) carry no alpha, from the first decoded one.
    opaque: HashMap<(Id, bool), bool>,
    /// Frames of the next second where a clip that is hidden now shows, and how far that was looked for.
    openings: BTreeSet<i64>,
    openings_to: i64,
    /// When `warm_luts` last ran.
    luts_warmed: Option<Instant>,
    /// The keys of the last `cut_in_keys` that belong to a clip hidden now: no lane reads toward them by itself.
    unhide_keys: HashSet<Key>,
    picture_present: bool,
    picture_generation: u64,
    compositor: CompositorSlot<ProgramCompositor>,
    /// Playing: the newest frame of each file drawn since play started (a stand-in never goes back behind it).
    played_through: super::played_through::PlayedThrough,

    compose_pending: bool,
    /// The last composite was dropped because the GPU was busy: the wanted frame is composited again on the next loop.
    compose_retry: bool,
    /// This engine in the process-wide count of playing engines (the automatic proxy holds back while any plays).
    activity: PlayMark,
    moved_since_tick: bool,
    /// After Play: the clock waits for the first picture and the pre-roll (`clock_hold.rs`).
    clock_hold: ClockHold,
    /// Diagnostics: when `play` was called, until the first decode and the first picture after it are logged.
    play_logged: Option<(Instant, bool)>,
    /// The clock start laid out on the display while the picture at the playhead is up (`awaiting_display_start`), and the
    /// display tick it last looked at.
    play_start: Option<(PlayStart, i64)>,
    /// Since when a started play waits for the window's first picture slot.
    slot_wait: Option<Instant>,
    /// The clock was started ahead of the laid-out start: an audio output needs a while before it moves.
    clock_ahead: bool,
    shown_frames: u64,
    skipped_frames: u64,
    /// Counts every start of a measured run: Play, a seek while playing, a loop wrap (`Status::run`).
    run_serial: u64,
    last_shown_frame: Option<i64>,
    late: LateFrames,
    played_span: Option<(i64, i64)>,
    compose_sum: f64,
    compose_count: u64,
    compose_calls: u64,

    warm_position: Option<Time>,
    /// Clips whose title / shape / Lottie picture the prefetch has drawn ahead (`warm_generator`); cleared with the timeline.
    rasters_warmed: HashSet<Id>,
    /// Clips whose title animation frames a draw-ahead was started for; cleared with the timeline and on a jump.
    titles_ahead: HashSet<Id>,
    warm_since: Option<Instant>,
    warm_queue: Vec<Key>,
    /// Passes of the paused cut-in warm-up at this playhead (`warm_cut_ins`): one opens a lane, the next positions it.
    warm_cut_passes: u8,
    warm_last: Instant,
    pacer: DisplayPacer,
    /// The display slot the playing position was last chosen for; the composite is tagged with it (`Shown::slot_us`).
    chosen_slot: Option<i64>,
    /// +1 / -1: the way the paused playhead moved last.
    scrub_direction: i64,
    fill_enabled: bool,
}

impl ProgramEngine {
    /// An engine for the render thread (or for a test that drives `handle` and `tick` itself).
    pub(crate) fn new(deps: EngineDeps, tx: Sender<Msg>, shared: Arc<Shared>) -> ProgramEngine {
        let frame_duration = Time::new(1, 25);
        let mut format = sq_core_model::SequenceFormat::new(frame_duration);
        format.width = 1920;
        format.height = 1080;
        let timeline = Timeline::new(Id::from_u128(0), "", format, Vec::new());
        if super::slot_queue::WAKE_ON_SLOT
            && let Some(display) = &deps.display
        {
            let wake = tx.clone();
            display.set_slot_waker(Arc::new(move || {
                let _ = wake.send(Msg::Wake);
            }));
        }
        let now = Instant::now();
        let strip_cap = key_strip::strip_cap(deps.frame_cache_bytes);
        if let Some(g) = &deps.gyro {
            // A Gyroflow analysis finished: draw again with the stabilized picture.
            let (tx, shared) = (tx.clone(), Arc::clone(&shared));
            g.maps.add_observer(Arc::new(move || {
                shared.post(&tx, Msg::Query(Box::new(|e: &mut ProgramEngine| e.compose())));
            }));
        }
        ProgramEngine {
            pool: LanePool::new(deps.workers),
            frame_cache_bytes: deps.frame_cache_bytes,
            captions: CaptionSlotLookup::new(&timeline),
            deps,
            tx,
            shared,
            stats: Arc::new(PlayStats::new()),
            want_gate: Arc::new(WantGate::default()),
            timeline,
            sequences: HashMap::new(),
            position: Time::ZERO,
            state: EngineState::Paused,
            quality: DecodeScale::Full,
            prefetch_halved: false,
            play_range: None,
            loops: false,
            shows_captions: true,
            shows_transparency_grid: false,
            output_size: None,
            color_bypass: None,
            look_preview: None,
            media_paths: HashMap::new(),
            last_error: None,
            gyro_failed: Mutex::new(None),
            gyro_waiting: false,
            gyro_redraw: Vec::new(),
            gyro_watch: super::gyro_gate::GyroWatch::default(),
            gyro_maps: Vec::new(),
            gyro_map_missing: None,
            gyro_ahead: super::gyro_ahead::GyroAhead::default(),
            sources: HashMap::new(),
            proxy_sources: HashMap::new(),
            proxy_opening: HashSet::new(),
            no_proxy: HashSet::new(),
            proxy_use: ProxyUse::DEFAULT,
            proxy_playback_media: HashSet::new(),
            proxy_reading: HashSet::new(),
            opening: HashSet::new(),
            open_failed: HashMap::new(),
            cancel: HashMap::new(),
            scrub_cancel: HashMap::new(),
            lanes: HashMap::new(),
            lane_opening: HashSet::new(),
            intra_files: HashMap::new(),
            refresh_count: 0,
            last_refresh: now,
            cache: HashMap::new(),
            cache_bytes: 0,
            cache_generation: 0,
            strip: Arc::new(KeyStrip::new(strip_cap)),
            in_flight: HashSet::new(),
            needed_at: HashMap::new(),
            idle_clock: (Duration::ZERO, None),
            idle_checked: Duration::ZERO,
            failed_keys: HashMap::new(),
            play_divisors: HashMap::new(),
            prefetch_countdown: 0,
            prefetch_keys: Vec::new(),
            cut_in_times: HashMap::new(),
            reads_backward: HashSet::new(),
            wanted: None,
            shown: None,
            shown_exact: true,
            view_px: None,
            shown_scaled: false,
            shown_lag: 0,
            wanted_requests: Vec::new(),
            all_requests: Vec::new(),
            hidden: BTreeSet::new(),
            replanning: false,
            opaque: HashMap::new(),
            openings: BTreeSet::new(),
            openings_to: i64::MIN,
            luts_warmed: None,
            unhide_keys: HashSet::new(),
            picture_present: false,
            picture_generation: 0,
            compositor: CompositorSlot::NotCreated,
            played_through: super::played_through::PlayedThrough::default(),
            compose_pending: false,
            compose_retry: false,
            activity: PlayMark::new(PlayActivity::shared()),
            moved_since_tick: false,
            clock_hold: ClockHold::Running,
            play_logged: None,
            play_start: None,
            slot_wait: None,
            clock_ahead: false,
            shown_frames: 0,
            skipped_frames: 0,
            run_serial: 0,
            last_shown_frame: None,
            late: LateFrames::default(),
            played_span: None,
            compose_sum: 0.0,
            compose_count: 0,
            compose_calls: 0,
            warm_position: None,
            rasters_warmed: HashSet::new(),
            titles_ahead: HashSet::new(),
            warm_since: None,
            warm_queue: Vec::new(),
            warm_cut_passes: 0,
            warm_last: now,
            pacer: DisplayPacer::default(),
            chosen_slot: None,
            scrub_direction: 1,
            fill_enabled: std::env::var_os("SQ_SCRUB_FILL").is_none_or(|v| v != "0"),
        }
    }

    // MARK: Thread loop

    /// The render thread: messages wake it at once, a tick runs at least every 2 ms while playing or scrubbing and every
    /// 10 ms otherwise.
    pub(crate) fn run(mut self, rx: &Receiver<Msg>) {
        loop {
            let busy = !self.state.rate().is_paused() || self.state.is_scrubbing();
            let wait = Duration::from_millis(if busy { 2 } else { 10 });
            let waited = super::frame_trace::enabled().then(Instant::now);
            let got = rx.recv_timeout(wait);
            if let Some(t) = waited {
                super::frame_trace::note_idle(t.elapsed().as_secs_f64() * 1e3);
            }
            match got {
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(m) => {
                    self.shared.taken(&m);
                    self.handle(m);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            // The whole backlog at once, so seeks queued behind a slow frame collapse to the newest (a scrub drag).
            let mut backlog = Vec::new();
            while let Ok(m) = rx.try_recv() {
                self.shared.taken(&m);
                backlog.push(m);
            }
            for m in super::seek_coalesce::coalesce_seeks(backlog) {
                if matches!(m, Msg::Stop) {
                    return;
                }
                self.handle(m);
            }
            self.tick();
            self.activity.set(!self.state.rate().is_paused() || self.state.is_scrubbing());
            self.compose_after_tick();
            self.plan_gyro_maps();
        }
    }

    /// The one compose of a loop pass: pictures that arrived during it (while playing) only marked the frame, so a burst of
    /// arrivals draws once, right after the tick, with no wait for the next one. A GPU retry draws too.
    pub(crate) fn compose_after_tick(&mut self) {
        if self.compose_retry || (self.compose_pending && !self.state.is_scrubbing()) {
            self.compose();
        }
    }

    /// A useful picture arrived: paused, it shows at once (a seek); playing or scrubbing it only marks the frame, and the
    /// loop composes once per pass (`compose_after_tick`; while scrubbing, `tick`).
    pub(crate) fn compose_for_arrival(&mut self) {
        if self.state.is_scrubbing() || !self.state.rate().is_paused() {
            self.compose_pending = true;
        } else {
            self.compose();
        }
    }

    /// No filling around the resting playhead from now on: a test that counts decodes counts only those the playhead asked
    /// for. Says whether the last fill (and every other decode) is done.
    #[cfg(test)]
    pub(crate) fn stop_filling_for_test(&mut self) -> bool {
        self.fill_enabled = false;
        self.in_flight.is_empty()
    }

    #[cfg(test)]
    /// A stabilized layer's gyro data is still loading, so nothing new is drawn (tests, status).
    pub(crate) fn gyro_waiting(&self) -> bool {
        self.gyro_waiting
    }

    /// How many times `compose` was entered (tests).
    #[cfg(test)]
    pub(crate) fn compose_calls(&self) -> u64 {
        self.compose_calls
    }

    pub(crate) fn handle(&mut self, m: Msg) {
        match m {
            Msg::Command(c) => self.command(c),
            Msg::Decoded { key, picture, scale } => {
                let stats = Arc::clone(&self.stats);
                stats.time(Stage::Arrive, || self.decoded(key, picture, scale));
            }
            Msg::Strip { media, gop, generation, outcome } => self.strip.finished(media, gop, generation, outcome),
            Msg::Finished { keys, error } => {
                let stats = Arc::clone(&self.stats);
                stats.time(Stage::Finish, || self.finished(&keys, error));
            }
            Msg::Wake => {}
            Msg::Opened { media, path, lane, result } => self.opened(media, &path, lane, result),
            Msg::ProxyOpened { media, path, result } => self.proxy_opened(media, &path, result),
            Msg::Query(f) => f(self),
            Msg::Stop => {}
        }
        self.publish_status();
    }

    fn command(&mut self, c: Command) {
        match c {
            Command::SetTimeline { timeline, sequences } => self.set_timeline(*timeline, sequences),
            Command::SetMedia(refs) => self.set_media(&refs),
            Command::MediaChanged(ids) => self.media_changed(&ids),
            Command::SetProxyUse(u) => self.set_proxy_use(u),
            Command::SetProxyPlaybackMedia(ids) => self.set_proxy_playback_media(ids),
            Command::ProxiesChanged(ids) => self.proxies_changed(&ids),
            Command::Play(r) => self.play(r),
            Command::Pause => self.pause_on_picture(),
            Command::Seek(t) => self.seek(t),
            Command::Step(n) => self.step(n),
            Command::BeginScrub => self.begin_scrub(),
            Command::Scrub(t) => self.move_to(t),
            Command::EndScrub => self.end_scrub(),
            Command::SetQuality(q) => self.set_quality(q),
            Command::SetViewSize(size) => self.view_px = Some(size),
            Command::SetPlayRange(r) => {
                self.play_range = r;
                self.pacer.set_bounds(r, self.loops);
            }
            Command::SetLoops(on) => {
                self.loops = on;
                self.pacer.set_bounds(self.play_range, on);
                self.refresh();
            }
            Command::SetPrefetchHalved(on) => {
                if on != self.prefetch_halved {
                    self.prefetch_halved = on;
                    self.prefetch_countdown = 0; // replan the window now (Swift `setPowerPolicy` bumps the generation)
                }
            }
            Command::SetShowsCaptions(on) => {
                if on != self.shows_captions {
                    self.shows_captions = on;
                    self.shown = None;
                    self.refresh();
                }
            }
            Command::SetOutputSize(size) => {
                if size != self.output_size {
                    self.output_size = size;
                    self.shown = None;
                    self.refresh();
                }
            }
            Command::SetTransparencyGrid(on) => {
                if on != self.shows_transparency_grid {
                    self.shows_transparency_grid = on;
                    self.shown = None;
                    self.refresh();
                }
            }
            Command::SetColorBypass(b) => self.set_color_bypass(b),
            Command::SetLookPreview(p) => {
                let p = p.map(|b| *b);
                if p != self.look_preview {
                    self.look_preview = p;
                    self.shown = None;
                    self.refresh();
                }
            }
            Command::SetFrameCacheBytes(n) => {
                self.frame_cache_bytes = n;
                self.refresh();
            }
        }
    }

    fn publish_status(&self) {
        let mut s = self.shared.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.position = self.position;
        s.rate = Some(self.state.rate());
        s.shown_frames = self.shown_frames;
        // Positions the playhead passed with nothing new on screen count already, not only once the next frame shows.
        let waiting = self.waiting_frames();
        s.skipped_frames = self.skipped_frames + waiting;
        s.late_frames = self.late.late();
        s.run = self.run_serial;
        s.clock_running = !self.clock_hold.is_held();
        s.max_lag = self.late.max_lag().max(if waiting > 0 { i64::try_from(waiting).unwrap_or(i64::MAX) } else { 0 });
        if s.first_late != self.late.first() {
            s.first_late = self.late.first().to_vec();
        }
        s.played_span = self.played_span;
        if s.last_error != self.last_error {
            s.last_error.clone_from(&self.last_error);
        }
        if s.compositor_failure.as_deref() != self.compositor.failure() {
            s.compositor_failure = self.compositor.failure().map(str::to_string);
        }
        s.cache_generation = self.cache_generation;
        s.cache_bytes = self.cache_bytes;
        s.mean_compose_ms = self.mean_compose_milliseconds();
        s.shown_lag = self.shown_lag;
    }

    // MARK: Public state (queries run on the render thread)

    pub fn position(&self) -> Time {
        self.position
    }
    pub fn rate(&self) -> PlaybackRate {
        self.state.rate()
    }
    pub fn state(&self) -> EngineState {
        self.state
    }
    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }
    pub fn stats(&self) -> &Arc<PlayStats> {
        &self.stats
    }
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }
    /// Layers at the playhead that are left out because an opaque picture covers them.
    pub fn hidden_layers(&self) -> usize {
        self.hidden.len()
    }
    /// The next frame at which a clip hidden now shows (playing, up to a second ahead).
    pub fn next_opening(&self) -> Option<i64> {
        self.openings.first().copied()
    }
    pub fn shown_frames(&self) -> u64 {
        self.shown_frames
    }
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }
    /// Frame positions the playhead has passed since the last frame that reached the screen, while playing. `display` counts
    /// a gap only when the next frame shows; a layer whose decoder delivers no picture at all (not even an old one to stand
    /// in) keeps `compose` waiting, so that frame never comes and the gap would never be counted. The wanted frame itself is
    /// not in it: it may still arrive in time.
    fn waiting_frames(&self) -> u64 {
        let Some(last) = self.last_shown_frame else { return 0 };
        if self.state.rate().is_paused() {
            return 0;
        }
        let here = self.position.frame_index(self.timeline.frame_duration());
        skipped_in_run(Some(last), here, self.state.rate().is_forward())
    }
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }
    /// A frame is on the monitor (not blanked).
    pub fn has_shown(&self) -> bool {
        self.shown.is_some()
    }
    /// Cached pictures decoded at `divisor` (1, 2, 4).
    pub fn cache_len_at(&self, divisor: u32) -> usize {
        self.cache.keys().filter(|k| k.divisor == divisor).count()
    }
    /// Test hook: whether the ordinary decode token of `media` is cancelled (the scrub's end must leave it alone).
    pub fn normal_token_cancelled(&self, media: Id) -> bool {
        self.cancel.get(&media).is_some_and(CancelToken::is_cancelled)
    }

    /// Whether the clock still waits after Play (first picture or pre-roll), for tests.
    pub fn clock_is_held(&self) -> bool {
        self.clock_hold.is_held()
    }
    /// The highest frame index cached at `divisor` (`None` = none), for tests.
    pub fn cache_last_index_at(&self, divisor: u32) -> Option<i64> {
        self.cache.keys().filter(|k| k.divisor == divisor).map(|k| k.index).max()
    }
    /// Where each decoder lane of `media` last read (`None` = unused), for tests.
    #[cfg(test)]
    pub(super) fn lane_positions(&self, media: Id) -> Vec<Option<i64>> {
        self.lanes.get(&media).map(|a| a.iter().map(|l| l.at).collect()).unwrap_or_default()
    }
    /// Test hook: where the lane of `media` reads (`at`..`to`), as after a scrub back inside a GOP.
    #[cfg(test)]
    pub(super) fn set_lane_for_test(&mut self, media: Id, at: i64, to: i64) {
        if let Some(l) = self.lanes.get_mut(&media).and_then(|a| a.first_mut()) {
            l.at = Some(at);
            l.to = to;
        }
    }
    /// Test hook: one pass of the paused cut-in warm-up at the playhead.
    #[cfg(test)]
    pub(super) fn warm_cut_ins_for_test(&mut self) {
        let keys: Vec<Key> = self.layers_at(self.position).iter().filter_map(|l| self.key_for(l)).collect();
        self.warm_cut_ins(&keys);
    }
    pub fn cache_bytes(&self) -> usize {
        self.cache_bytes
    }
    pub fn picture_generation(&self) -> u64 {
        self.picture_generation
    }
    /// The keys of the frame wanted at the playhead, bottom to top.
    /// The media's file is open, its decoder holds memory (tests).
    pub fn is_open(&self, media: Id) -> bool {
        self.sources.contains_key(&media)
    }
    /// The media's proxy is open (tests).
    pub fn proxy_open(&self, media: Id) -> bool {
        self.proxy_sources.contains_key(&media)
    }
    pub fn wanted_keys(&self) -> Vec<Key> {
        self.wanted.as_ref().map(|w| w.keys.clone()).unwrap_or_default()
    }
    /// The monitor shows the exact pictures of the wanted frame (not a nearby stand-in).
    pub fn is_showing_exact_frame(&self) -> bool {
        self.shown.is_some() && self.shown == self.wanted && self.shown_exact
    }
    /// Playing and the frame at the playhead is not on screen yet (its pictures are still decoding).
    pub fn is_waiting_for_frame(&self) -> bool {
        !self.state.rate().is_paused() && self.wanted.is_some() && self.shown != self.wanted
    }
    /// True when the shown picture is the exact one for the playhead (no stand-in, nothing still opening).
    pub fn is_picture_settled(&self) -> bool {
        match &self.wanted {
            None => self.picture_present,
            Some(w) => {
                self.shown.as_ref() == Some(w) && self.shown_exact && self.opening.is_empty() && self.picture_present
            }
        }
    }
    /// The wanted frame is on screen with its exact pictures and nothing it needs is still opening (a GPU composite or an
    /// empty frame; `is_picture_settled` additionally wants a composite).
    pub fn is_frame_settled(&self) -> bool {
        self.wanted.is_some()
            && self.shown == self.wanted
            && self.shown_exact
            && !self.wanted_requests.iter().any(|r| self.opening.contains(&r.media))
    }
    pub fn mean_compose_milliseconds(&self) -> f64 {
        if self.compose_count > 0 { self.compose_sum / self.compose_count as f64 } else { 0.0 }
    }

    // MARK: Setup

    fn set_timeline(&mut self, timeline: Timeline, sequences: HashMap<Id, Timeline>) {
        self.captions = CaptionSlotLookup::new(&timeline);
        self.timeline = timeline;
        self.sequences = sequences;
        self.warm_position = None;
        self.rasters_warmed.clear();
        self.titles_ahead.clear();
        if let Some(r) = self.deps.rasters.as_ref() {
            r.restart_ahead();
        }
        self.wanted = None;
        self.shown = None;
        self.prepare_gyro();
        self.refresh();
    }

    /// Starts the gyro analysis of every stabilized clip now (project open, edit), so the data is ready before the first
    /// frame of the clip is composed. The top sequence and every nested one.
    fn prepare_gyro(&mut self) {
        self.gyro_ahead.clear();
        let Some(hook) = &self.deps.gyro else { return };
        let all = std::iter::once(&self.timeline).chain(self.sequences.values());
        let clips = super::gyro_gate::stabilized_media(all);
        // The engine keeps every stabilized clip's analysis (no eviction storm with many clips) and runs a few at a time.
        hook.maps.expect_clips(clips.len());
        self.gyro_ahead.set_active(!clips.is_empty() && !hook.wait);
        for (media, o) in clips {
            if let Some(path) = self.media_paths.get(&media) {
                hook.maps.prepare(path, &o);
            }
        }
        // The ones under and near the playhead go first.
        for l in self.layers_at(self.position) {
            self.prioritize_gyro(&l);
        }
    }

    /// The analysis of this layer's clip is needed soon: it moves to the front of the engine's queue.
    fn prioritize_gyro(&self, l: &LayerRequest) {
        let (Some(hook), Some(o), Some(path)) = (&self.deps.gyro, &l.gyro, self.media_paths.get(&l.media)) else {
            return;
        };
        hook.maps.prioritize(path, o);
    }

    /// Mid-play entry into a stabilized clip whose data is still loading: after `GYRO_FIRST_WAIT` the clock and the sound
    /// hold like at Play (the last picture stays); `tick` releases them when the picture is composed.
    fn hold_clock_for_gyro(&mut self, waited: Duration) {
        if self.state.rate().is_paused() || self.clock_hold.is_held() || waited < super::gyro_gate::GYRO_FIRST_WAIT {
            return;
        }
        self.deps.clock.stop();
        self.clock_hold = ClockHold::Held { since: Instant::now() };
        self.play_start = None;
        self.slot_wait = None;
        self.last_shown_frame = None; // the hold is not a dropped run
        self.run_serial += 1;
        sq_core_time::milestones::note("play: clock held, stabilized clip still analysing");
    }

    fn set_media(&mut self, refs: &[MediaRef]) {
        let paths: HashMap<Id, String> = refs.iter().map(|r| (r.id, r.path.clone())).collect();
        // A relinked item (Reconnect Media) reads from its new file; the open error of its old path goes away with it.
        let moved: HashSet<Id> = paths
            .iter()
            .filter(|(id, p)| self.media_paths.get(id).is_some_and(|old| old != *p))
            .map(|(id, _)| *id)
            .collect();
        // Also an item that came or went: its LUT may have failed for want of a file.
        let mut changed = moved.clone();
        changed.extend(paths.keys().filter(|id| !self.media_paths.contains_key(id)));
        changed.extend(self.media_paths.keys().filter(|id| !paths.contains_key(id)));
        self.media_paths = paths;
        for id in &moved {
            self.strip.invalidate(*id);
        }
        self.prepare_gyro();
        if let Some(c) = &self.deps.color {
            c.invalidate_media(&changed);
        }
        if !moved.is_empty() {
            if self.last_error.as_deref().is_some_and(|e| e.starts_with("open ")) {
                self.last_error = None;
            }
            self.media_changed(&moved);
        }
    }

    fn media_changed(&mut self, ids: &HashSet<Id>) {
        for id in ids {
            self.sources.remove(id);
            self.proxy_sources.remove(id);
            self.no_proxy.remove(id);
            self.open_failed.remove(id);
            self.opaque.retain(|(m, _), _| m != id);
            self.lanes.remove(id);
            self.intra_files.remove(id);
            // Jobs of the old file stop; a fresh token serves the new one.
            if let Some(t) = self.cancel.insert(*id, CancelToken::new()) {
                t.cancel();
            }
            if let Some(t) = self.scrub_cancel.remove(id) {
                t.cancel();
            }
        }
        self.cache.retain(|k, _| !ids.contains(&k.media));
        self.in_flight.retain(|k| !ids.contains(&k.media));
        self.recount_cache();
        self.refresh();
    }

    fn set_quality(&mut self, q: DecodeScale) {
        if q == self.quality {
            return;
        }
        self.quality = q;
        // Decodes queued or running for the old quality stop between pictures; a fresh token serves the new quality, so
        // its jobs do not wait behind the old backlog of the same decoder.
        for token in self.cancel.values_mut() {
            std::mem::replace(token, CancelToken::new()).cancel();
        }
        for (_, token) in self.scrub_cancel.drain() {
            token.cancel();
        }
        self.play_divisors.clear();
        if !self.state.rate().is_paused() {
            // Playing: the pictures of the old quality stay and stand in (the compositor scales them) until the first
            // picture of the new quality for the position arrives, so the step leaves no hole. The cache budget
            // evicts them as the new ones fill it.
            self.refresh();
            return;
        }
        self.cache.clear();
        self.recount_cache();
        if let Some(c) = self.compositor.ready_mut() {
            c.drop_planes();
        }
        self.shown = None;
        self.refresh();
    }

    fn set_color_bypass(&mut self, bypass: Option<ColorBypass>) {
        let value = bypass.filter(|b| !b.is_empty());
        if value == self.color_bypass {
            return;
        }
        self.color_bypass = value;
        self.shown = None;
        self.refresh();
    }

    fn recount_cache(&mut self) {
        self.cache_bytes = self.cache.values().map(|p| p.bytes).sum();
        self.cache_generation += 1;
    }

    // MARK: Transport

    /// The one writer of `state`: a refused transition (see `EngineState::next`) leaves it as it was.
    fn transition(&mut self, event: Event) {
        if let Ok(next) = self.state.next(event) {
            self.state = next;
        }
    }

    fn play(&mut self, r: PlaybackRate) {
        if r != self.state.rate() {
            self.clear_holds(); // a new direction or speed: the cut may never come
        }
        if r.is_paused() {
            self.pause_on_picture();
            return;
        }
        self.transition(Event::Play(r));
        // Play from behind a loop's end starts at its beginning (the running clock would wrap there at once).
        if let Some(l) = self.loop_region()
            && r.is_forward()
            && self.position >= l.end()
        {
            self.move_to(l.start);
        }
        self.pacer.reset();
        self.play_start = None;
        self.slot_wait = None;
        self.clock_ahead = false;
        // The look-ahead (titles of the first seconds included) runs on the first refresh of the run, not up to 10 later.
        self.prefetch_countdown = 0;
        self.played_through.clear();
        // From the frame on screen: frames that never showed before the first new one count as dropped.
        self.shown_frames = 0;
        self.skipped_frames = 0;
        self.run_serial += 1;
        let here = self.position.frame_index(self.timeline.frame_duration());
        self.last_shown_frame = Some(here);
        self.late.start(here);
        self.played_span = Some((here, here));
        self.stats.reset();
        self.play_divisors.clear();
        self.compose_sum = 0.0;
        self.compose_count = 0;
        // The clock and the sound start when the picture at the playhead is on screen (`release_clock`): a cold 4K file
        // needs 0.2 to 1 s for its first frame, and a clock that ran meanwhile left the decoder chasing a playhead it never
        // caught.
        self.clock_hold = ClockHold::Held { since: Instant::now() };
        self.play_logged = Some((Instant::now(), false));
        sq_core_time::milestones::note("play: requested, clock held for the start picture");
    }

    /// Swift `PlayStart` on the engine's loop: with a display link that reports present times, the clock stays parked on the
    /// start position until the start is laid out so every tick's frame falls mid-frame; true while waiting. Without a link
    /// (headless, no present timestamps) it is false at once: the clock starts now, as before.
    /// A window that presents once per picture names the slots, and the start is laid out on them: the frame after the start
    /// picture goes to the first slot the engine can still reach, the next one to the slot after it. Laid out on the link's
    /// refreshes instead, the clock started two pictures before that slot and their frames never showed.
    fn awaiting_display_start(&mut self) -> bool {
        let Some(display) = self.deps.display.clone() else { return false };
        let fd = self.timeline.frame_duration();
        let rate = self.state.rate();
        let slot = display.picture_slot(fd.value() * 1_000_000 / fd.timescale().max(1));
        let Some(tick) = slot.or_else(|| display.read()).filter(|t| t.present_us.is_some()) else { return false };
        let now = Instant::now();
        let host_now = display.micros(now) as f64 / 1e6;
        if slot.is_none() && self.play_start.is_none() {
            // The window takes a refresh or two to begin presenting at the picture's rate.
            let since = *self.slot_wait.get_or_insert(now);
            if now.duration_since(since) < FIRST_SLOT_LIMIT {
                return true;
            }
        }
        if slot.is_some() && self.play_start.as_ref().is_some_and(|(p, _)| !p.is_named() && p.host_start().is_none()) {
            self.play_start = None; // the slots came after all
        }
        let (start, clock_delay) = (self.position, self.deps.clock.start_delay());
        let (ps, last) = self.play_start.get_or_insert_with(|| {
            let ps = PlayStart::new(start, rate).with_clock_delay(clock_delay);
            (if slot.is_some() { ps.on_named_slots() } else { ps }, i64::MIN)
        });
        if *last != tick.at_us && ps.is_named() == slot.is_some() {
            *last = tick.at_us;
            let present = tick.present_us.map(|p| p as f64 / 1e6);
            let speed = (f64::from(rate.num().unsigned_abs()) / f64::from(rate.den().max(1))).max(1.0);
            let interval = tick.interval_us as f64 / 1e6;
            let step = match slot {
                // A slot's tick lies ahead of now; the start needs real time.
                Some(_) => ps.tick(present, host_now, fd, interval),
                None => ps.tick(present, tick.at_us as f64 / 1e6, fd, interval / speed),
            };
            match step {
                PlayStep::StartNow => return false,
                PlayStep::Led { position, .. } => {
                    self.chosen_slot = slot.and(tick.present_us);
                    self.move_to(fd * position.frame_index(fd));
                }
                PlayStep::Hold => {}
            }
        }
        let Some((ps, _)) = &self.play_start else { return false };
        match ps.host_start() {
            Some(hs) if host_now >= hs => {
                self.position = ps.clock_position(host_now).snapped(fd);
                self.pacer.prime(ps.last_led(), ps.last_host_lead());
                false
            }
            _ => {
                if !self.clock_ahead
                    && ps.clock_start().is_some_and(|at| host_now >= at)
                    && ps.host_start() != ps.clock_start()
                {
                    self.clock_ahead = true;
                    self.deps.clock.start(ps.start(), rate);
                }
                true
            }
        }
    }

    /// The next `PREROLL_FRAMES` frames of every visible video layer, in play direction and inside the clip, are cached (or
    /// failed); true when no layer needs a picture.
    fn frames_ahead_ready(&self) -> bool {
        if !self.hidden.is_empty() {
            // A cover that ends inside the pre-roll: the clip under it is ready too.
            let fd = self.timeline.frame_duration();
            let here = self.position.frame_index(fd);
            let to = here + super::clock_hold::PREROLL_FRAMES;
            let ready = |f: &i64| {
                self.visible_layers_at(fd * *f)
                    .iter()
                    .filter(|l| self.is_hidden_now(l.clip))
                    .all(|l| self.peek_key(l).is_some_and(|k| self.has_picture_at_least(&k) || self.has_failed(&k)))
            };
            if self.openings_to < to || !self.openings.range(here + 1..=to).next().is_none_or(ready) {
                return false;
            }
        }
        let forward = self.state.rate().is_forward();
        self.wanted_requests.iter().filter(|l| l.generator.is_none()).all(|l| {
            // A layer whose file is not open yet has nothing cached ahead.
            let Some(k) = self.peek_key(l) else { return false };
            let Some(src) = self.sources.get(&l.media) else { return false };
            let count = if k.proxy { self.proxy_sources.get(&k.media) } else { Some(src) }
                .map_or(src.frame_count() as i64, |s| s.frame_count() as i64);
            let start = l.source_start.map(|t| src.frame_index(t));
            let end = l.source_end.map(|t| src.frame_index(t));
            ahead_indices(k.index, forward, count, start, end).into_iter().all(|i| {
                let key = Key { index: i, ..k };
                self.has_picture_at_least(&key) || self.has_failed(&key)
            })
        })
    }

    fn release_clock(&mut self) {
        let held = self.clock_hold.waited();
        self.clock_hold = ClockHold::Running;
        // Starting the master clock starts the audio at the playhead (every rate: |rate| != 1 keeps the pitch).
        let started = Instant::now();
        if !std::mem::take(&mut self.clock_ahead) {
            self.deps.clock.start(self.position, self.state.rate());
        }
        sq_core_time::milestones::note(&format!(
            "play: clock released after {:.0} ms held, clock.start took {:.1} ms",
            held.map_or(0.0, |h| h.as_secs_f64() * 1e3),
            started.elapsed().as_secs_f64() * 1e3
        ));
    }

    /// Pause from the user: playback stops on the picture in the window. The engine is some frames ahead of it (it composes for
    /// coming display slots); stopped at its own position the picture jumped 3 frames on after every Pause.
    fn pause_on_picture(&mut self) {
        let at = if self.clock_hold.is_held() { None } else { self.shared.position_in_window() };
        // Only a picture this run composed just now: not one from before a seek or a loop's wrap.
        let fd = self.timeline.frame_duration();
        let ahead = at
            .map(|t| (self.position.frame_index(fd) - t.frame_index(fd)) * i64::from(self.state.rate().num().signum()));
        self.pause_at(at.filter(|_| ahead.is_some_and(|n| (1..=PAUSE_BACK).contains(&n))));
    }

    fn pause(&mut self) {
        self.pause_at(None);
    }

    fn pause_at(&mut self, at: Option<Time>) {
        if self.state.rate().is_paused() {
            return;
        }
        self.transition(Event::Pause);
        self.clock_hold = ClockHold::Running;
        self.play_start = None;
        self.slot_wait = None;
        self.clock_ahead = false;
        self.deps.clock.stop();
        if let Some(t) = at {
            self.position = t;
        }
        self.notify_position();
        if std::mem::take(&mut self.shown_scaled) {
            self.shown = None; // the picture shown was composed at the monitor size: draw it again at full size
        }
        self.refresh(); // the paused frame from the original at full detail (a no-op when the keys did not change)
    }

    fn clear_holds(&mut self) {
        for all in self.lanes.values_mut() {
            for l in all {
                l.hold_until = None;
            }
        }
    }

    fn seek(&mut self, t: Time) {
        self.clear_holds();
        self.titles_ahead.clear();
        self.played_through.clear();
        // A jump is not a dropped run: the next picture starts the count again.
        self.last_shown_frame = None;
        self.run_serial += 1;
        if !self.state.rate().is_paused() && !self.clock_hold.is_held() {
            // Playing: the master clock follows the jump (flushes the audio to the new place).
            self.deps.clock.seek(t.max(Time::ZERO).snapped(self.timeline.frame_duration()));
        }
        if std::mem::take(&mut self.clock_ahead) {
            // The sound was on its way to a start that no longer counts.
            self.deps.clock.stop();
            self.play_start = None;
        }
        self.move_to(t);
    }

    fn step(&mut self, frames: i32) {
        self.pause_on_picture();
        let fd = self.timeline.frame_duration();
        self.move_to(self.position + fd * i64::from(frames));
    }

    fn begin_scrub(&mut self) {
        self.pause();
        self.transition(Event::BeginScrub);
        self.play_divisors.clear();
    }

    fn end_scrub(&mut self) {
        if !self.state.is_scrubbing() {
            return;
        }
        self.transition(Event::EndScrub);
        if play_trace() {
            sq_os::errln!("[play-trace] {:.3}s end scrub at {:?}", trace_clock(), self.position);
        }
        // The scrub's own preview decodes (a coarser picture than the paused one) still queued or running: the exact pictures
        // replace them, and the decoder is busy with them first. Real project, 4K 140 Mb/s H.264: the last scrub job (a
        // 23-frame GOP, 430 ms) ran on after the scrub, then the exact decode restarted the same GOP (600 ms), so Play 1.1 s
        // later still waited 450 ms for its first picture. Other jobs of the file (proxy, cut-in warm-ups) keep their token.
        for (_, token) in self.scrub_cancel.drain() {
            token.cancel();
        }
        // Preview pictures (stamped by the decoder, no loop filter) leave the cache; the exact ones decode again.
        // Every decoder a scrub job may have switched: originals, proxies and lanes (a proxy left in preview mode kept decoding
        // pictures that are dropped outside a scrub, so its frames never arrived).
        for s in self.sources.values().chain(self.proxy_sources.values()) {
            s.set_preview(false);
        }
        for all in self.lanes.values() {
            for l in all {
                l.source.set_preview(false);
            }
        }
        let before = self.cache.len();
        self.cache.retain(|_, p| p.frame.quality() == DecodeQuality::Full);
        if self.cache.len() != before {
            self.recount_cache();
            self.shown = None;
        }
        self.refresh();
    }

    fn notify_position(&self) {
        if let Some(f) = &self.deps.on_position {
            f(self.position);
        }
    }

    // MARK: Clock

    /// Once per loop: advances the playhead from the master clock while playing and keeps decoding.
    pub(crate) fn tick(&mut self) {
        self.fill_strip();
        if let Some(waited) = self.clock_hold.waited() {
            let first_picture = match &self.wanted {
                Some(w) => self.shown.as_ref() == Some(w),
                None => false,
            };
            let ahead = first_picture && self.frames_ahead_ready();
            if play_trace() {
                static SEEN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
                let now = u8::from(first_picture) | (u8::from(ahead) << 1);
                if SEEN.swap(now, std::sync::atomic::Ordering::Relaxed) != now {
                    sq_os::errln!(
                        "[play-trace] {:.3}s hold {:.0} ms: first picture {first_picture}, frames ahead ready {ahead}",
                        trace_clock(),
                        waited.as_secs_f64() * 1e3
                    );
                }
            }
            let mut step = ClockHold::step(waited, first_picture, ahead);
            if self.gyro_waiting && step == HoldStep::Release {
                step = HoldStep::WaitFirstPicture; // until the data is there or the analysis failed
            }
            let release = step == HoldStep::Release;
            let waited_out = waited > FIRST_PICTURE_LIMIT;
            if release && (waited_out || !self.awaiting_display_start()) {
                self.play_start = None;
                self.slot_wait = None;
                self.release_clock();
            } else if release {
                // The display link lays the clock start out: the start frame, then the frames for the glass, in order.
                self.refresh();
                self.publish_status();
                return;
            } else {
                self.refresh(); // nothing moves while the first picture decodes
                self.publish_status();
                return;
            }
        }
        if !self.state.rate().is_paused() {
            let fd = self.timeline.frame_duration();
            let rate = self.state.rate();
            let mut now = self.deps.clock.now();
            // Loop: the clock left the loop and continues at its other end (the audio follows the clock seek).
            let region = self.loop_region();
            if let Some(to) = region.and_then(|r| loop_wrap(now, r, rate)) {
                self.deps.clock.seek(to);
                now = to;
                self.last_shown_frame = None; // the wrap is a jump, not dropped frames
                self.run_serial += 1;
            }
            // The frame the clock is inside of (floor, as the Swift host clock).
            let t = fd * now.frame_index(fd);
            let end = self.timeline.duration();
            let forward = rate.is_forward();
            // A loop never reaches the timeline's edges: it wraps inside them.
            let edge = if region.is_some() {
                None
            } else if t >= end && forward {
                Some(if end > fd { end - fd } else { Time::ZERO })
            } else if t <= Time::ZERO && !forward {
                Some(Time::ZERO)
            } else {
                None
            };
            if let Some(at) = edge {
                self.move_to(at);
                self.pause();
                self.publish_status();
                return;
            }
            let led = self.led_position(now, t, end, forward, region);
            self.move_to(led);
        } else if self.state.is_scrubbing() {
            if self.compose_pending && !self.moved_since_tick {
                self.compose();
            }
            if !self.moved_since_tick {
                self.fill_step();
            }
            self.moved_since_tick = false;
        } else {
            self.fill_step();
            self.warm_step();
        }
        self.publish_status();
    }

    /// The frame position a playing tick shows: the clock frame `t`, or (with a running display) the frame for the clock
    /// plus the display lead, changing only at display ticks, phase-locked between them (`display_pacing`). The picture
    /// never leads out of the timeline: it stops at the last frame while the clock is still inside.
    fn led_position(&mut self, now: Time, t: Time, end: Time, forward: bool, region: Option<TimeRange>) -> Time {
        let Some(display) = self.deps.display.clone() else { return t };
        let fd = self.timeline.frame_duration();
        let host_now = display.micros(Instant::now());
        let tick = display.read_paced();
        self.chosen_slot = tick.filter(|t| display.is_slot_tick(t)).and_then(|t| t.present_us);
        let p = self.pacer.position(tick, host_now, now, self.state.rate(), fd);
        if super::frame_trace::enabled() {
            let us = |t: Time| t.value() * 1_000_000 / t.timescale().max(1);
            super::frame_trace::note_pacing(
                host_now,
                us(now),
                p.frame_index(fd),
                tick.and_then(|t| t.present_us).unwrap_or(0),
            );
        }
        if let Some(r) = region {
            // Looping: the picture, ahead of the clock, is past the wrap before the clock is.
            return if r.contains(now) { wrapped(p, r) } else { t };
        }
        if forward {
            if p >= end && t < end { t.max(if end > fd { end - fd } else { Time::ZERO }) } else { p }
        } else if p < Time::ZERO && t >= Time::ZERO {
            Time::ZERO
        } else {
            p
        }
    }

    /// The span a looping engine plays: the play range inside the timeline, at least one frame (Swift `loopRegion`).
    fn loop_region(&self) -> Option<TimeRange> {
        if !self.loops {
            return None;
        }
        let fd = self.timeline.frame_duration();
        let dur = self.timeline.duration();
        let last = if fd > Time::ZERO && dur > Time::ZERO {
            let n = dur.frame_index(fd);
            fd * (if fd * n == dur { n - 1 } else { n }).max(0)
        } else {
            Time::ZERO
        };
        let end = last + fd;
        let a = self.play_range.map_or(Time::ZERO, |r| r.start.max(Time::ZERO));
        let b = self.play_range.map_or(end, |r| r.end().min(end));
        (b - a >= fd).then(|| TimeRange::from_end(a, b))
    }

    fn move_to(&mut self, t: Time) {
        let snapped = t.max(Time::ZERO).snapped(self.timeline.frame_duration());
        if snapped == self.position && self.shown.is_some() {
            // Same frame: re-plan at most at display cadence (the loop ticks faster than frames change).
            if self.last_refresh.elapsed() >= Duration::from_millis(8) {
                self.refresh();
            }
            return;
        }
        if self.state.rate().is_paused() && snapped != self.position {
            self.scrub_direction = if snapped > self.position { 1 } else { -1 };
        }
        self.position = snapped;
        self.moved_since_tick = true;
        self.stats.time(Stage::Position, || self.notify_position());
        self.refresh();
    }

    // MARK: Planning

    fn layers_at(&self, t: Time) -> Vec<LayerRequest> {
        let seqs = &self.sequences;
        let resolve = |id: Id| seqs.get(&id);
        self.timeline.video_layers(t, &resolve, &LayerHooks::plain(), None)
    }

    /// `layers_at` without the clips that will be under a cover then (`hidden_in`, planned ahead).
    fn visible_layers_at(&self, t: Time) -> Vec<LayerRequest> {
        let all = self.layers_at(t);
        let hidden = self.hidden_in(&all, false);
        if hidden.is_empty() { all } else { visible(&all, &hidden) }
    }

    /// The layers of one frame nobody can see (`LayerOcclusion`). `now`: the frame at the playhead, whose cover must have a
    /// picture to draw; otherwise a frame further on, where a file known to be opaque counts. Nothing is hidden while
    /// scrubbing (each step is another frame, its cover not decoded yet) and in reverse (the look-ahead reads forward).
    fn hidden_in(&self, layers: &[LayerRequest], now: bool) -> BTreeSet<usize> {
        let rate = self.state.rate();
        if !self.deps.skips_hidden
            || self.state.is_scrubbing()
            || !(rate.is_paused() || rate.is_forward())
            || layers.iter().filter(|l| l.generator.is_none()).count() < 2
        {
            return BTreeSet::new();
        }
        LayerOcclusion::evaluate(layers, &self.timeline.format, |l| self.cover_size(l, now)).hidden
    }

    /// The size of `l`'s layer when its picture surely covers that rectangle; see `hidden_in` for `now`.
    fn cover_size(&self, l: &LayerRequest, now: bool) -> Option<CoverSize> {
        let k = self.peek_key(l)?;
        let src = self.sources.get(&l.media)?;
        if self.has_failed(&k) {
            return None;
        }
        if now {
            let (_, p) = self.picture_for(&k, true)?;
            if !super::hidden_layers::is_opaque(p.frame.pixel_format) {
                return None;
            }
        } else if self.opaque.get(&(l.media, k.proxy)) != Some(&true) {
            return None;
        }
        Some(super::hidden_layers::drawn_size(&src.info))
    }

    fn is_hidden_now(&self, clip: Id) -> bool {
        self.hidden.iter().any(|i| self.all_requests.get(*i).is_some_and(|l| l.clip == clip))
    }

    /// Playing with a clip under a cover: looks once at every frame of the next second (a few per refresh) for the end of
    /// the cover, also when it is one frame long, so the prefetch has the clip's pictures when it shows.
    fn look_for_openings(&mut self) {
        // More than the pre-roll, so that Play never waits for a second look.
        const PER_REFRESH: i64 = 8;
        let fd = self.timeline.frame_duration();
        let here = self.position.frame_index(fd);
        if self.hidden.is_empty() {
            self.openings.clear();
            self.openings_to = here;
            return;
        }
        let rate = self.state.rate();
        let fps = fd.timescale() as f64 / fd.value().max(1) as f64;
        let ahead = super::gyro_ahead::frames_ahead(fps, rate.num() as f64 / rate.den().max(1) as f64);
        if self.openings_to < here || self.openings_to > here + ahead {
            self.openings_to = here;
        }
        self.openings = self.openings.split_off(&(here + 1));
        for _ in 0..PER_REFRESH {
            if self.openings_to >= here + ahead {
                break;
            }
            self.openings_to += 1;
            let opens = self.visible_layers_at(fd * self.openings_to).iter().any(|l| self.is_hidden_now(l.clip));
            if opens && !self.openings.contains(&(self.openings_to - 1)) {
                self.prefetch_countdown = 0;
            }
            if opens {
                self.openings.insert(self.openings_to);
            }
        }
    }

    /// Picks the frame for `position`: composites it when every picture it needs is decoded, else asks for them (and a few
    /// frames ahead while playing).
    fn refresh(&mut self) {
        let plan_start = Instant::now();
        self.last_refresh = plan_start;
        let stats = Arc::clone(&self.stats);
        let all = stats.time(Stage::VideoLayers, || self.layers_at(self.position));
        let hidden = self.hidden_in(&all, true);
        if play_trace() && hidden.len() != self.hidden.len() {
            sq_os::errln!(
                "[play-trace] {:.3}s pos {:?} hidden layers {} of {}",
                trace_clock(),
                self.position,
                hidden.len(),
                all.len()
            );
        }
        let requests = visible(&all, &hidden);
        self.all_requests = all;
        self.hidden = hidden;
        let keys: Vec<Key> = requests.iter().filter_map(|l| self.key_for(l)).collect();
        self.reads_backward.clear();
        for l in &requests {
            if l.reversed
                && let Some(k) = self.peek_key(l)
            {
                self.reads_backward.insert(k);
            }
        }
        self.wanted = Some(Wanted { position: self.position, keys: keys.clone() });
        self.wanted_requests = requests;
        let playing = !self.state.rate().is_paused();
        self.want_gate.set(&keys, playing);
        // Paused below Full: the picture a Play would read (the proxy's) decodes first and stands in for the original.
        let companions: Vec<Key> = self.wanted_requests.iter().filter_map(|l| self.play_key(l)).collect();
        self.want_gate.extend(&companions);
        self.want_gate.set_forward(playing && self.state.rate().is_forward() && self.reads_backward.is_empty());
        // Parked (not scrubbing) the lead-in of every layer decodes too, each on its own lane, so Play starts with the
        // frames ahead ready instead of waiting out the pre-roll for a lane that first seeks.
        let ahead = if playing || !self.state.is_scrubbing() { self.lead_frames() } else { 0 };
        self.refresh_count += 1;
        let mut claimed: HashMap<Id, HashSet<usize>> = HashMap::new();
        // Lowest index first: of two layers of one file, the earlier one keeps the lane that is reading toward it.
        let mut order: Vec<Key> = keys.iter().copied().collect::<HashSet<_>>().into_iter().collect();
        order.sort_by_key(|k| (k.index, k.media));
        let mut first: Vec<Key> = companions.iter().copied().collect::<HashSet<_>>().into_iter().collect();
        first.sort_by_key(|k| (k.index, k.media));
        for k in first.into_iter().chain(order) {
            self.request(k, ahead, &mut claimed, false);
        }
        if playing {
            self.look_for_openings();
            self.warm_luts();
            self.prefetch(&mut claimed);
        } else {
            self.prefetch_keys.clear();
        }
        let mut kept = keys.clone();
        kept.extend(&companions);
        self.drop_idle_lanes();
        self.close_idle_media(&kept);
        self.failed_keys.retain(|_, t| t.elapsed() <= FAILED_RETRY);
        self.trim_cache(&kept);
        if playing {
            stats.add(Stage::Plan, plan_start.elapsed().as_secs_f64() * 1e3, 1);
        }
        self.compose();
    }

    /// Decoded lead per layer: 8, or `SQ_LEAD_FRAMES=<n>` (A/B, 0..=120), kept inside a third of the frame-cache budget
    /// (`lead_cap`): a big n cannot outgrow the cache the trim works to.
    fn lead_frames(&self) -> i64 {
        let Some(n) = lead_frames_env() else { return 8 };
        let layers = self.wanted.as_ref().map_or(1, |w| w.keys.len().max(1));
        // The newest cached picture sizes a frame; none yet: a 4K NV12 frame.
        let frame = self.cache.values().map(|p| p.bytes).max().unwrap_or(12 << 20).max(1);
        lead_cap(n, self.frame_cache_bytes, frame, layers)
    }

    /// The cache keeps what it holds up to the budget (the frames behind the playhead stay: the ruler's cache strip and a
    /// step back use them); over it, the pictures farthest from this frame (and the clips coming up) go first, down to
    /// three quarters of the budget so the trim does not run again at once.
    fn trim_cache(&mut self, keys: &[Key]) {
        let mut total = self.cache_bytes;
        if total <= self.frame_cache_bytes {
            return;
        }
        let (wanted, ahead, lead) = (keys, &self.prefetch_keys, prefetch_ahead());
        let distance = |k: &Key| trim_distance(wanted, ahead, lead, k);
        // Each picture's distance once (not inside the sort's comparator).
        let mut ranked: Vec<(Key, i64)> = self.cache.keys().map(|k| (*k, distance(k))).collect();
        // Equal distance (an on-screen frame and a cut-in lead frame are both 0): the picture on screen goes last.
        ranked.sort_by_key(|r| (std::cmp::Reverse(r.1), wanted.contains(&r.0)));
        let mut doomed = Vec::new();
        for (k, _) in ranked {
            if total <= self.frame_cache_bytes / 4 * 3 {
                break;
            }
            if let Some(p) = self.cache.remove(&k) {
                total -= p.bytes;
                doomed.push(p);
            }
        }
        self.recount_cache();
        sq_core_time::milestones::note(&format!(
            "cache trim: {} pictures dropped, {} MB left of a {} MB budget",
            doomed.len(),
            self.cache_bytes >> 20,
            self.frame_cache_bytes >> 20
        ));
        // Freeing a few hundred MB of pictures is not for the render thread either.
        let _ = std::thread::Builder::new().name("sq-graveyard".into()).spawn(move || {
            sq_os::thread::set_current_thread_role(sq_os::thread::Role::Background);
            drop(doomed);
        });
    }

    // MARK: Keys

    fn key_for(&mut self, l: &LayerRequest) -> Option<Key> {
        if l.generator.is_some() {
            return None;
        }
        let stats = Arc::clone(&self.stats);
        stats.time(Stage::Key, || self.media_key(l, true))
    }

    /// The key a layer shows now, without opening files or remembering divisors (the compositor's source lookup and the
    /// cache strip).
    fn peek_key(&self, l: &LayerRequest) -> Option<Key> {
        if l.generator.is_some() {
            return None;
        }
        let src = self.sources.get(&l.media)?;
        Some(self.key_of(l, src, None))
    }

    fn media_key(&mut self, l: &LayerRequest, remember: bool) -> Option<Key> {
        if l.generator.is_some() {
            return None;
        }
        let src = self.source(l.media)?;
        let mut remembered = None;
        let key = self.key_of(l, &src, if remember { Some(&mut remembered) } else { None });
        if let Some(d) = remembered {
            self.play_divisors.insert(l.media, d);
        }
        self.note_proxy_switch(l.media, key.proxy);
        Some(key)
    }

    fn key_of(&self, l: &LayerRequest, src: &MediaSource, remember: Option<&mut Option<u32>>) -> Key {
        let index = src.frame_index(l.source_time);
        let mut divisor = self.quality.divisor() as u32;
        // The Mac `ProxyUse` contexts: scrubbing, playing or warming read reduced pictures; paused reads the original.
        if self.state.is_warming() || self.state.is_scrubbing() || !self.state.rate().is_paused() {
            let d = self
                .play_divisors
                .get(&l.media)
                .copied()
                .unwrap_or(u32::MAX)
                .min(divisor.max(playback_layer_detail(l)));
            if let Some(r) = remember {
                *r = Some(d);
            }
            divisor = d;
        }
        // Scrub preview: a picture beyond 1080p is read at a quarter of each side (smaller download and upload per frame);
        // the paused frame after the scrub is the normal, exact one.
        if self.state.is_scrubbing() && src.info.width * src.info.height > PREVIEW_PIXELS {
            divisor = divisor.max(4);
        }
        let mut key = Key::new(l.media, index, divisor);
        key.proxy = self.reads_proxy(l.media);
        key
    }

    /// The key a Play from this paused playhead would read for the layer, when that is the proxy's picture (below Full
    /// quality, or a media set to play from its proxy) and the proxy is open; `None` otherwise (also while playing,
    /// scrubbing or warming: the layer's own key is already that picture). The paused seek decodes it first and shows it,
    /// so the Play finds the proxy decoder open and positioned instead of cold-starting it behind the original's decode.
    fn play_key(&self, l: &LayerRequest) -> Option<Key> {
        let paused = self.state.rate().is_paused() && !self.state.is_scrubbing() && !self.state.is_warming();
        let m = l.media;
        if l.generator.is_some()
            || !paused
            || !proxy_read_allowed(false, true, self.proxy_use, self.quality, self.proxy_playback_media.contains(&m))
        {
            return None;
        }
        let proxy = self.proxy_sources.get(&m)?;
        let divisor = self
            .play_divisors
            .get(&m)
            .copied()
            .unwrap_or(u32::MAX)
            .min((self.quality.divisor() as u32).max(playback_layer_detail(l)));
        let mut key = Key::new(m, proxy.frame_index(l.source_time), divisor);
        key.proxy = true;
        Some(key)
    }

    /// One log line when a media's pictures start or stop coming from its proxy.
    fn note_proxy_switch(&mut self, media: Id, reads: bool) {
        if reads == self.proxy_reading.contains(&media) {
            return;
        }
        if reads {
            self.proxy_reading.insert(media);
        } else {
            self.proxy_reading.remove(&media);
        }
        let name = self.media_paths.get(&media).map_or_else(String::new, |p| p.clone());
        let (state, uses) = (self.state, self.proxy_use);
        sq_core_time::milestones::note(&format!(
            "proxy: monitor {} the proxy of {name} ({state:?}, use scrubbing={} playback={})",
            if reads { "switched to" } else { "left" },
            uses.scrubbing,
            uses.playback
        ));
    }

    /// Scrubbing or playing, the state allows proxies, playback is not at Full, and the media's proxy is open (paused and warming: the original).
    fn reads_proxy(&self, media: Id) -> bool {
        let scrubbing = self.state.is_scrubbing();
        let playing = !scrubbing && !self.state.is_warming() && !self.state.rate().is_paused();
        proxy_read_allowed(scrubbing, playing, self.proxy_use, self.quality, self.proxy_playback_media.contains(&media))
            && self.proxy_sources.contains_key(&media)
    }

    fn source_of(&self, k: &Key) -> Option<Arc<MediaSource>> {
        if k.proxy { self.proxy_sources.get(&k.media) } else { self.sources.get(&k.media) }.cloned()
    }

    fn set_proxy_playback_media(&mut self, ids: HashSet<Id>) {
        if ids == self.proxy_playback_media {
            return;
        }
        self.proxy_playback_media = ids;
        let open: Vec<Id> = self.sources.keys().copied().collect();
        open.into_iter().for_each(|m| self.ensure_proxy(m));
        self.refresh();
    }

    fn set_proxy_use(&mut self, u: ProxyUse) {
        if u == self.proxy_use {
            return;
        }
        self.proxy_use = u;
        let ids: Vec<Id> = self.sources.keys().copied().collect();
        ids.into_iter().for_each(|m| self.ensure_proxy(m));
        self.refresh();
    }

    /// Their proxies were made, replaced or deleted: the pictures and decoders of them go, the open runs again.
    fn proxies_changed(&mut self, ids: &HashSet<Id>) {
        for id in ids {
            self.proxy_sources.remove(id);
            self.no_proxy.remove(id);
            self.opaque.remove(&(*id, true));
        }
        self.cache.retain(|k, _| !(k.proxy && ids.contains(&k.media)));
        self.in_flight.retain(|k| !(k.proxy && ids.contains(&k.media)));
        self.recount_cache();
        let open: Vec<Id> = ids.iter().filter(|m| self.sources.contains_key(m)).copied().collect();
        open.into_iter().for_each(|m| self.ensure_proxy(m));
        self.refresh();
    }

    /// Opens the media's proxy off the render thread when a state may use it and the opener has not said no.
    fn ensure_proxy(&mut self, media: Id) {
        if !(self.proxy_use.scrubbing || self.proxy_use.playback || self.proxy_playback_media.contains(&media))
            || self.proxy_sources.contains_key(&media)
            || self.proxy_opening.contains(&media)
            || self.no_proxy.contains(&media)
        {
            return;
        }
        let Some(path) = self.media_paths.get(&media).cloned() else { return };
        self.proxy_opening.insert(media);
        let (opener, tx, stats) = (Arc::clone(&self.deps.opener), self.tx.clone(), Arc::clone(&self.stats));
        let _ = std::thread::Builder::new().name("sq-open-proxy".into()).spawn(move || {
            // The decoder opened here makes its ffmpeg frame threads, which inherit this class on macOS.
            sq_os::thread::set_current_thread_role(sq_os::thread::Role::Decode);
            let result = opener
                .open_for(std::path::Path::new(&path), media, MonitorUse::Playing)
                .map(|r| r.map(|o| Box::new(MediaSource::from_opened(o, &stats))).map_err(|e| e.to_string()));
            let _ = tx.send(Msg::ProxyOpened { media, path, result });
        });
    }

    fn proxy_opened(&mut self, media: Id, path: &str, result: Option<Result<Box<MediaSource>, String>>) {
        self.proxy_opening.remove(&media);
        if self.media_paths.get(&media).map(String::as_str) != Some(path) {
            // Relinked while the proxy opened: this answer is for the old file. The new file's open found the mark still
            // set and asked for no proxy, so the dropped answer asks now (a new file still opening asks in `opened`).
            if self.sources.contains_key(&media) {
                self.ensure_proxy(media);
            }
            return;
        }
        match result {
            Some(Ok(s)) => {
                self.proxy_sources.insert(media, Arc::new(*s));
            }
            other => {
                let why = match other {
                    Some(Err(e)) => e,
                    _ => "none ready".to_string(),
                };
                sq_core_time::milestones::note(&format!("proxy: no proxy for {path}: {why}"));
                self.no_proxy.insert(media);
            }
        }
        self.refresh();
    }

    /// The media's open file; `None` while it opens (off the render thread: an open reads the index and starts a decoder,
    /// up to 400 ms for a 4K file) or when it failed to open.
    fn source(&mut self, media: Id) -> Option<Arc<MediaSource>> {
        if let Some(s) = self.sources.get(&media) {
            return Some(Arc::clone(s));
        }
        let path = self.media_paths.get(&media)?.clone();
        if self.open_failed.contains_key(&media) || self.opening.contains(&media) {
            return None;
        }
        self.opening.insert(media);
        self.spawn_open(media, path, false);
        None
    }

    fn spawn_open(&self, media: Id, path: String, lane: bool) {
        let (opener, tx, stats) = (Arc::clone(&self.deps.opener), self.tx.clone(), Arc::clone(&self.stats));
        let _ = std::thread::Builder::new().name("sq-open".into()).spawn(move || {
            // The decoder opened here makes its ffmpeg frame threads, which inherit this class on macOS.
            sq_os::thread::set_current_thread_role(sq_os::thread::Role::Decode);
            let name =
                std::path::Path::new(&path).file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            sq_core_time::milestones::mark(&format!("media open started {name}"));
            let result = opener
                .open(std::path::Path::new(&path), media)
                .map(|o| Box::new(MediaSource::from_opened(o, &stats)))
                .map_err(|e| e.to_string());
            sq_core_time::milestones::mark(&format!("media opened (probe + decoder) {name}"));
            let _ = tx.send(Msg::Opened { media, path, lane, result });
        });
    }

    fn opened(&mut self, media: Id, path: &str, lane: bool, result: Result<Box<MediaSource>, String>) {
        if lane {
            self.lane_opening.remove(&media);
        } else {
            self.opening.remove(&media);
        }
        if self.media_paths.get(&media).map(String::as_str) != Some(path) {
            self.refresh(); // relinked while opening: open the new file
            return;
        }
        match result {
            Ok(s) if lane => {
                let used = self.refresh_count;
                if let Some(all) = self.lanes.get_mut(&media) {
                    all.push(Lane::new(Arc::new(*s), used));
                }
                self.prefetch_countdown = 0; // the prefetch that asked for it runs again now
            }
            Ok(s) => {
                self.sources.insert(media, Arc::new(*s));
                self.ensure_proxy(media);
            }
            Err(e) if lane => {
                self.last_error = Some(format!("open {path}: {e}"));
            }
            Err(e) => {
                self.open_failed.insert(media, e.clone());
                self.last_error = Some(format!("open {path}: {e}"));
            }
        }
        self.refresh();
    }

    // MARK: Decode requests

    fn has_failed(&self, k: &Key) -> bool {
        self.failed_keys.get(k).is_some_and(|t| t.elapsed() <= FAILED_RETRY)
    }

    /// Decodes `k` and up to `ahead` frames after it that are neither cached nor on their way, on the lane of its file that
    /// reads toward it.
    fn request(&mut self, k: Key, ahead: i64, claimed: &mut HashMap<Id, HashSet<usize>>, prefetching: bool) {
        // The reverse window decodes once per GOP what a backward read needs. Playing only (a paused step or scrub keeps
        // the forward fill): the source falls when the timeline plays backwards or the clip is reversed, not both.
        // shortcut: only `Clip::reversed`; a speed ramp that runs backwards in places reads forward. Upgrade with
        // evaluation.rs head_back/tail_back when a project shows it.
        let playing = !self.state.rate().is_paused();
        let rate_back = playing && !self.state.rate().is_forward();
        let clip_back = self.reads_backward.contains(&k);
        if if prefetching { playing && clip_back && !rate_back } else { playing && clip_back != rate_back } {
            self.request_reverse(k, claimed);
            return;
        }
        // Scrubbing: a step that lands in a GOP decodes the GOP from its sync sample up to the frame once and keeps every
        // picture, so the next steps in it (either way) read the cache instead of restarting the decoder at the key frame.
        // The frames are the exact ones (no skipped references); only the cache keeps what the decoder had to make anyway.
        if self.state.is_scrubbing()
            && !prefetching
            && !self.cache.contains_key(&k)
            && !self.in_flight.contains(&k)
            && let Some(base) = self.source_of(&k)
        {
            let lo = Self::gop_window_start(&base, k.index);
            if lo < k.index {
                if let Some(src) = self.lane_for(&Key { index: lo, ..k }, k.index - lo + ahead, claimed, false) {
                    self.decode_missing(&src, &k, lo, k.index + ahead);
                }
                return;
            }
        }
        let Some(src) = self.lane_for(&k, ahead, claimed, prefetching) else {
            if play_trace() {
                sq_os::errln!(
                    "[play-trace] {:.3}s pos {:?} request frame {} no lane (prefetch {prefetching})",
                    trace_clock(),
                    self.position,
                    k.index
                );
            }
            return;
        };
        let last = (src.frame_count() as i64 - 1).min(k.index + ahead);
        if play_trace() {
            sq_os::errln!(
                "[play-trace] {:.3}s pos {:?} request frame {}..{} lane {} (prefetch {prefetching}) div {} scrubbing {} playing {}",
                trace_clock(),
                self.position,
                k.index,
                last,
                src.id,
                k.divisor,
                self.state.is_scrubbing(),
                !self.state.rate().is_paused()
            );
        }
        self.decode_missing(&src, &k, k.index, last);
    }

    /// Playing: a frame already decoded at another quality (the pictures a quality step leaves behind) is shown scaled by the
    /// compositor, so it is not decoded again at the new quality. The new quality starts after the last such frame, and the
    /// step leaves no hole while it catches up (night 2026-11-23: the 4K H.264 step to Half re-decoded the whole read-ahead at
    /// full cost and the cache ran dry 0.6 s later, a 236 ms gap).
    fn stands_in_while_playing(&self, k: &Key) -> bool {
        !self.state.rate().is_paused()
            // Only a picture of the same or a finer size stands in (a Half picture never replaces a Full one: an up-step
            // must decode Full again).
            && self.cache.keys().any(|c| c.media == k.media && c.index == k.index && c.proxy == k.proxy && c.divisor <= k.divisor)
    }

    /// Whether the picture for `k` is on hand at its size or a finer one of the same frame (a picture the paused frame or a
    /// divisor change left behind). The compositor draws it as the exact picture, so the pre-roll, the exactness of a shown frame
    /// and the stand-in count all use this, not the strict key: `decode_missing` never decodes such a frame again while playing,
    /// so a strict check waited for a picture that never came (the pre-roll ran out its whole half second).
    fn has_picture_at_least(&self, k: &Key) -> bool {
        self.cache.contains_key(k)
            || self
                .cache
                .keys()
                .any(|c| c.media == k.media && c.index == k.index && c.proxy == k.proxy && c.divisor <= k.divisor)
    }

    /// Decodes the frames of `lo..=hi` that are neither cached, in flight nor failed (one call, first to last missing).
    fn decode_missing(&mut self, src: &Arc<MediaSource>, k: &Key, lo: i64, hi: i64) {
        let missing: Vec<i64> = (lo..=lo.max(hi))
            .filter(|i| {
                let key = Key { index: *i, ..*k };
                !self.cache.contains_key(&key)
                    && !self.stands_in_while_playing(&key)
                    && !self.in_flight.contains(&key)
                    && !self.has_failed(&key)
            })
            .collect();
        if let (Some(first), Some(last)) = (missing.first(), missing.last()) {
            self.decode(src, k, *first..=*last);
        }
    }

    /// Playing backwards: a long-GOP decoder reaches a frame only from its GOP's sync sample, so asking for one frame per
    /// tick decoded the GOP once per frame and the monitor showed stand-ins only. Instead the window from the sync sample
    /// up to the playhead decodes forward once and plays backwards out of the cache; once the playhead is within
    /// `REVERSE_LEAD` frames of the window's start, the window before it is asked for too (Swift: `Prefetch` reverse
    /// window, one GOP per decode).
    /// The first frame of the window that serves frame `i`: its GOP's sync sample.
    // shortcut: a GOP longer than REVERSE_WINDOW decodes from its sync sample again for each window (bounded memory, more
    // decoding); a per-GOP decode that keeps every picture would need the budget to allow it.
    fn gop_window_start(base: &MediaSource, i: i64) -> i64 {
        let start = usize::try_from(i).map_or(0, |u| base.demuxer.index().decode_start_index(u)) as i64;
        start.max(i - REVERSE_WINDOW).max(0)
    }

    fn request_reverse(&mut self, k: Key, claimed: &mut HashMap<Id, HashSet<usize>>) {
        let Some(base) = self.source_of(&k) else { return };
        let window = |i: i64| Self::gop_window_start(&base, i);
        let lo = window(k.index);
        let Some(src) = self.lane_for(&Key { index: lo, ..k }, k.index - lo, claimed, false) else { return };
        self.decode_missing(&src, &k, lo, k.index);
        if lo > 0 && k.index - lo < REVERSE_LEAD {
            let before = lo - 1;
            self.decode_missing(&src, &k, window(before), before);
        }
    }

    /// While playing, every 10 refreshes: opens the files of the clips 0.5 to 3.5 s ahead and decodes their first frames
    /// there, so a cut does not wait for an open and a cold decoder. A picture a playing lane reads toward is left to it.
    fn prefetch(&mut self, claimed: &mut HashMap<Id, HashSet<usize>>) {
        self.prefetch_countdown -= 1;
        if self.prefetch_countdown > 0 {
            return;
        }
        self.prefetch_countdown = 10;
        let speed = f64::from(self.state.rate().num()) / f64::from(self.state.rate().den());
        let keys = self.cut_in_keys(&super::power_policy::prefetch_seconds(self.prefetch_halved), speed);
        self.prefetch_keys.clone_from(&keys);
        for k in keys {
            self.request(k, prefetch_ahead(), claimed, true);
        }
    }

    /// The first visible picture of every video clip that shows up within `seconds` (timeline seconds at `speed`) of the
    /// playhead and is not on screen now. Titles, shapes and Lottie clips are drawn ahead on the way (`warm_generator`).
    fn cut_in_keys(&mut self, seconds_ahead: &[f64], speed: f64) -> Vec<Key> {
        let fd = self.timeline.frame_duration();
        let mut keys: Vec<Key> = Vec::new();
        self.cut_in_times.clear();
        self.unhide_keys.clear();
        // The first frame a hidden clip shows at (`look_for_openings`), then the samples.
        let here = self.position.frame_index(fd);
        let opening = self.openings.range(here + 1..).next().map(|f| f - here);
        let samples = seconds_ahead
            .iter()
            .map(|seconds| (seconds * speed * fd.timescale() as f64 / fd.value() as f64).round() as i64);
        for frames in opening.into_iter().chain(samples) {
            let mut t = self.position + fd * frames;
            // Looping: what lies past the wrap is decoded before the clock gets there.
            if let Some(r) = self.loop_region()
                && r.contains(self.position)
            {
                t = wrapped(t, r);
            }
            if t < Time::ZERO {
                continue;
            }
            for l in self.visible_layers_at(t) {
                self.prioritize_gyro(&l); // a stabilized clip coming up: its analysis goes first, so no hold is needed
                if l.generator.is_some() {
                    self.warm_generator(&l, t);
                    continue;
                }
                // Deviation from the Swift engine: a clip already on screen keeps reading on its own lane (the Swift loop
                // opened a lane for every far-ahead index of the clip it was playing: 4 decoders for one clip in 5 s).
                if self.wanted_requests.iter().any(|w| w.clip == l.clip) {
                    continue;
                }
                // A clip that shows up before `t`: warm its first visible frame, where the cut (or a transition's incoming
                // side, which shows the clip before its own start) lands.
                let (first, cut_frame) = self
                    .first_visible_frame(l.clip, self.position, t)
                    .unwrap_or_else(|| (l.clone(), t.frame_index(fd)));
                if let Some(k) = self.key_for(&first)
                    && !keys.contains(&k)
                {
                    if first.reversed
                        && let Some(pk) = self.peek_key(&first)
                    {
                        self.reads_backward.insert(pk);
                    }
                    // The cut itself, the same in every re-plan: the sample time `t` slid with the playhead, so a hold never
                    // reached its cut and `hold_survives` cleared it at the next plan (Dreh 26.11: 460 ms gap at 17.0 s).
                    self.cut_in_times.insert(k, fd * cut_frame);
                    self.warm_gyro(&first, k.index);
                    if self.is_hidden_now(l.clip) {
                        self.unhide_keys.insert(k);
                    }
                    keys.push(k);
                }
            }
        }
        // An edit removed or moved a cut inside the planned range: its warmed lane is nobody's to hold.
        let plan_ahead = Time::seconds(seconds_ahead.iter().copied().fold(0.0, f64::max).ceil() as i64);
        let position = self.position;
        for (media, all) in self.lanes.iter_mut() {
            let cuts: Vec<Time> =
                self.cut_in_times.iter().filter(|(k, _)| k.media == *media).map(|(_, t)| *t).collect();
            for l in all {
                if let Some(h) = l.hold_until
                    && !hold_survives(h, &cuts, position, plan_ahead)
                {
                    l.hold_until = None;
                }
            }
        }
        keys
    }

    /// Paused: opens and positions the lanes of the clips that cut in within the first seconds of a play, so the cut does not
    /// meet a decoder that is still opening or reads from its sync sample (real project, second video layer at 2.5 s: three
    /// stand-in frames, a 66 ms gap). The lanes of what is on screen are claimed first, so the warm-up never seeks them away.
    fn warm_cut_ins(&mut self, playhead_keys: &[Key]) {
        let mut claimed: HashMap<Id, HashSet<usize>> = HashMap::new();
        // Read-only: `lane_for` would move the lane (seek, reach), and a later scrub or step reads from where it stands.
        // A playhead picture served from the cache leaves its lane ahead of it (`at` > index after a scrub back inside a
        // GOP), so no lane "reaches" it: the lane nearest to it is still the playhead's and stays claimed.
        for k in playhead_keys {
            let Some(all) = self.lanes.get(&k.media) else { continue };
            let pick = all.iter().position(|l| l.reaches(k.index)).or_else(|| {
                (0..all.len())
                    .filter(|i| all[*i].at.is_some())
                    .min_by_key(|i| all[*i].at.map_or(i64::MAX, |at| (at - k.index).abs()))
            });
            if let Some(i) = pick {
                claimed.entry(k.media).or_default().insert(i);
            }
        }
        for _ in 0..4 {
            self.draw_ahead(); // the first second of a play
        }
        let keys = self.cut_in_keys(&super::power_policy::START_CUT_SECONDS, 1.0);
        // The paused gate drops a decode nothing at the playhead wants: the cut-in pictures are wanted for this warm-up.
        self.want_gate.extend(&keys);
        self.transition(Event::BeginWarm);
        for k in keys {
            self.request(k, prefetch_ahead(), &mut claimed, true);
        }
        self.transition(Event::EndWarm);
    }

    /// A title, shape or Lottie clip that shows up before `t`: draws its first visible picture on a short-lived thread now, so
    /// the composite of that frame finds it kept (`LayerRasters` keeps the last picture per reference). Drawn inside the
    /// composite it cost 16-22 ms on the render thread: the frame after a title's start came 50-100 ms late (real project,
    /// 9.97 s, 10.47 s, 13.43 s). Once per clip until the timeline changes. `SQ_RASTER_WARM=0` switches it off.
    /// The frames of a title's In/Out text animation are drawn ahead too (`RasterProvider::layer_ahead`), once per clip
    /// and jump, also for a title already on screen (its Out animation lies ahead): each is a full CPU text draw
    /// (49-72 ms for a 240 pt title with a wide shadow), 18 composites in a row came late on the real project.
    fn warm_generator(&mut self, l: &LayerRequest, t: Time) {
        if !raster_warm_enabled() {
            return;
        }
        if self.deps.rasters.as_ref().is_some_and(|r| r.draws_window()) {
            return; // `draw_ahead` announces it
        }
        let on_screen = self.wanted_requests.iter().any(|w| w.clip == l.clip);
        let first_picture = !on_screen && !self.rasters_warmed.contains(&l.clip);
        let frames_ahead = self.titles_ahead.insert(l.clip);
        if !first_picture && !frames_ahead {
            return;
        }
        let Some(rasters) = self.deps.rasters.clone() else { return };
        let mut first =
            if on_screen { None } else { self.first_visible(l.clip, self.position, t) }.unwrap_or_else(|| l.clone());
        // As in the composite: a plain text clip's animations need its length (the out phase).
        if first.clip_duration.is_none() {
            first.clip_duration = self.clip_length(first.clip);
        }
        if first_picture {
            self.rasters_warmed.insert(l.clip);
        }
        let format = self.timeline.format.clone();
        let frame_duration = self.timeline.frame_duration();
        let trace = play_trace().then(|| (trace_clock(), l.clip, first.local_time));
        let _ = std::thread::Builder::new().name("sq-raster-warm".into()).spawn(move || {
            let started = Instant::now();
            if first_picture {
                let _ = rasters.layer(&first, &format);
            }
            let first_ms = started.elapsed().as_secs_f64() * 1e3;
            let ahead = if frames_ahead { rasters.layer_ahead(&first, &format, frame_duration) } else { 0 };
            if let Some((t, clip, local)) = trace {
                sq_os::errln!(
                    "[play-trace] {t:.3}s warm title clip {clip:?} local {local:?} took {first_ms:.0} ms, {ahead} animation frames ahead in {:.0} ms",
                    started.elapsed().as_secs_f64() * 1e3 - first_ms
                );
            }
        });
    }

    /// The layer of `clip` at the first frame in (`from`, `to`] where it shows, `to` being a frame where it does and `from` one
    /// where it does not (`first_visible.rs`: a coarse scan, then halving, so a look-ahead of seconds costs a handful of layer
    /// plans and a hidden middle part cannot hide the first visible one). A transition's incoming clip shows before its own
    /// start (the dissolve starts a second early): warming only its start left the first frames of the dissolve to a cold
    /// decode, one frame lost at the dissolve and stand-ins while the lane caught up.
    /// Starts the gyro warp map of a cut-in clip's first frame ahead of the cut: computed on the render thread at the cut
    /// it held the picture 440 ms (Dreh 26.11, 460 ms gap at 16.9 s).
    fn warm_gyro(&self, l: &LayerRequest, index: i64) {
        let (Some(o), Some(hook)) = (l.gyro.as_ref(), self.deps.gyro.as_ref()) else { return };
        let (Some(path), Some(src)) = (self.media_paths.get(&l.media), self.sources.get(&l.media)) else { return };
        let Some(ts) = Self::gyro_time(src, index) else { return };
        hook.maps.warm(path, o, ts);
    }

    /// The gyro clock's time of picture `index` of `src`.
    fn gyro_time(src: &MediaSource, index: i64) -> Option<i64> {
        let e = usize::try_from(index).ok().and_then(|i| src.demuxer.index().entries().get(i))?;
        Some(sq_core_masks::GyroflowOptions::timestamp_microseconds(e.pts))
    }

    /// The maps of the stabilized pictures the next second shows, along the sequence as it plays (rate, direction, loop, cuts),
    /// are computed on the engine's map thread before their frames come. Also while paused and after a jump, so a Play finds
    /// them. A few frames are planned per loop pass.
    fn plan_gyro_maps(&mut self) {
        if !self.gyro_ahead.is_active() || self.state.is_scrubbing() {
            return;
        }
        let rate = self.state.rate();
        let paused = rate.is_paused();
        let fd = self.timeline.frame_duration();
        let speed = if paused { 1.0 } else { rate.num() as f64 / rate.den().max(1) as f64 };
        let fps = fd.timescale() as f64 / fd.value().max(1) as f64;
        let count = super::gyro_ahead::frames_ahead(fps, speed);
        let (region, end) = (self.loop_region().filter(|r| r.contains(self.position)), self.timeline.duration());
        let frames: Vec<i64> = (0..count)
            .map(|i| self.position + fd * if speed < 0.0 { -i } else { i })
            .map(|t| region.map_or(t, |r| wrapped(t, r)))
            .filter(|t| *t >= Time::ZERO && *t < end)
            .map(|t| t.frame_index(fd))
            .collect();
        let now = Instant::now();
        for frame in self.gyro_ahead.unplanned(&frames, paused, now) {
            let mut asks = Some(Vec::new());
            for l in self.visible_layers_at(fd * frame) {
                let (Some(o), Some(path)) = (l.gyro, self.media_paths.get(&l.media)) else { continue };
                // What a Play reads: the proxy's picture carries the proxy's time.
                let time = self.play_key(&l).or_else(|| self.peek_key(&l)).and_then(|k| {
                    let src = if k.proxy { self.proxy_sources.get(&k.media) } else { self.sources.get(&k.media) };
                    Self::gyro_time(src?, k.index)
                });
                match (time, &mut asks) {
                    (Some(ts), Some(all)) => all.push((path.clone(), o, ts)),
                    _ => asks = None, // its file is not open yet
                }
            }
            self.gyro_ahead.plan(frame, asks, now);
        }
        if let Some(hook) = &self.deps.gyro {
            for (path, o, ts) in self.gyro_ahead.due(&frames, now) {
                hook.maps.warm(path, o, *ts);
            }
        }
    }

    fn first_visible(&self, clip: Id, from: Time, to: Time) -> Option<LayerRequest> {
        self.first_visible_frame(clip, from, to).map(|(r, _)| r)
    }

    /// `first_visible` with the frame index where the clip first shows.
    fn first_visible_frame(&self, clip: Id, from: Time, to: Time) -> Option<(LayerRequest, i64)> {
        let fd = self.timeline.frame_duration();
        let layer_at = |frame: i64| self.visible_layers_at(fd * frame).into_iter().find(|x| x.clip == clip);
        let end = to.frame_index(fd);
        let at_end = layer_at(end)?;
        let frame = super::first_visible::earliest_visible(
            from.frame_index(fd),
            end,
            super::first_visible::scan_stride(fd),
            |f| layer_at(f).is_some(),
        );
        Some((if frame == end { at_end } else { layer_at(frame).unwrap_or(at_end) }, frame))
    }

    fn decode(&mut self, src: &Arc<MediaSource>, key: &Key, range: RangeInclusive<i64>) {
        sq_core_time::milestones::mark("first decode request");
        let media = key.media;
        let keys: Vec<Key> = range.clone().map(|i| Key { index: i, ..*key }).collect();
        self.in_flight.extend(keys.iter().copied());
        let scale = self.quality;
        let reduce = key.divisor.max(1);
        let name = self
            .media_paths
            .get(&media)
            .and_then(|p| std::path::Path::new(p).file_name())
            .map_or_else(|| media.to_string(), |n| n.to_string_lossy().into_owned());
        // Scrubbing a clip only software can decode: the decoder skips its loop filter.
        let scrubbing = self.state.is_scrubbing();
        let preview = self.state.is_scrubbing() && src.can_preview();
        if self.state.is_scrubbing() {
            src.set_preview(preview);
        }
        let threaded = !self.state.rate().is_paused();
        let token = if is_scrub_preview_job(self.state.is_scrubbing(), key.divisor, self.quality.divisor() as u32) {
            self.scrub_cancel.entry(media).or_default().clone()
        } else {
            self.cancel.entry(media).or_default().clone()
        };
        let token_c = token.clone();
        let (gate, tx, stats, src) =
            (Arc::clone(&self.want_gate), self.tx.clone(), Arc::clone(&self.stats), Arc::clone(src));
        let proxy = key.proxy;
        // Trace only: when the job was queued, so the start line shows the queue wait apart from the decode time.
        let submitted = play_trace().then(trace_clock);
        let queued_at = Instant::now();
        // Urgent: the frame on screen wants a picture of this range; anything else (a cut-in ahead, a fill) is background.
        // Decided once at submit: a job gone stale after a scrub keeps the flag, harmless (it returns at once when its turn comes).
        let urgent = self
            .wanted
            .as_ref()
            .is_some_and(|w| w.keys.iter().any(|wk| wk.media == media && range.contains(&wk.index)));
        self.pool.submit_with(src.id, urgent, move || {
            // The finish message goes out even when the job panics or is dropped as stale.
            struct Finish {
                tx: Sender<Msg>,
                keys: Vec<Key>,
                error: Option<String>,
            }
            impl Drop for Finish {
                fn drop(&mut self) {
                    let _ =
                        self.tx.send(Msg::Finished { keys: std::mem::take(&mut self.keys), error: self.error.take() });
                }
            }
            let mut finish = Finish { tx: tx.clone(), keys, error: None };
            // SQ_TRACE_JSON: the time in the pool queue, then the run (the span ends when the job returns).
            sq_os::trace::since("decode", "queue wait", queued_at, || {
                format!("clip={} lane={} urgent={urgent}", name.replace(' ', "_"), src.id)
            });
            let _run = sq_os::trace::span_args("decode", "job", || {
                format!(
                    "clip={} frames={}..{} lane={} urgent={urgent} q={scale:?} div={reduce} proxy={proxy}",
                    name.replace(' ', "_"),
                    range.start(),
                    range.end(),
                    src.id
                )
            });
            let traced = play_trace().then(|| (trace_clock(), name.clone(), range.clone(), src.id));
            if let Some((t, n, r, id)) = &traced {
                let wait = submitted.map_or(0.0, |q| (t - q) * 1e3);
                sq_os::errln!("[play-trace] {t:.3}s job start {n} {r:?} lane {id} queued {wait:.0} ms");
            }
            struct TraceEnd(Option<(f64, String, RangeInclusive<i64>, u64)>);
            impl Drop for TraceEnd {
                fn drop(&mut self) {
                    if let Some((t, n, r, id)) = self.0.take() {
                        sq_os::errln!(
                            "[play-trace] {:.3}s job end {n} {r:?} lane {id} took {:.0} ms",
                            trace_clock(),
                            (trace_clock() - t) * 1e3
                        );
                    }
                }
            }
            let _trace_end = TraceEnd(traced);
            // The decoder is free now: a scrub moved on if nothing in the range is wanted any more.
            // Playing forward, an urgent job that the playhead already passed is skipped: the decoder reads on forward.
            let skip = if token.is_cancelled() {
                Some("token cancelled")
            } else if gate.is_stale(media, &range) {
                Some("stale")
            } else if urgent && gate.is_late(media, &range) {
                Some("late (playhead passed)")
            } else {
                None
            };
            if let Some(why) = skip {
                sq_core_time::milestones::note(&format!("job skipped before decode: media {media} frames {range:?} urgent {urgent} reason {why}"));
                return;
            }
            // Trace only: pictures the decoder handed over vs pictures sent on (a cancelled token drops them silently).
            let (calls, sent) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let deliver: Arc<dyn Fn(i64, Picture) + Send + Sync> = {
                let (tx, token) = (tx.clone(), token.clone());
                let (calls, sent) = (Arc::clone(&calls), Arc::clone(&sent));
                // Per-frame trace: the time between two deliveries is one picture's decode and conversion.
                let lap = super::frame_trace::enabled().then(|| Mutex::new(Instant::now()));
                Arc::new(move |i, picture| {
                    if play_trace() {
                        sq_os::errln!("[play-trace] {:.3}s delivered frame {i} of {media}", trace_clock());
                    }
                    if let Some(lap) = &lap {
                        let mut t = lap.lock().unwrap_or_else(PoisonError::into_inner);
                        super::frame_trace::note_decode(media, t.elapsed().as_secs_f64() * 1e3);
                        *t = Instant::now();
                    }
                    calls.fetch_add(1, Ordering::Relaxed);
                    if !token.is_cancelled() {
                        sent.fetch_add(1, Ordering::Relaxed);
                        let key = Key { media, index: i, proxy, divisor: reduce };
                        let _ = tx.send(Msg::Decoded { key, picture, scale });
                    }
                })
            };
            let stop: sq_media::video_decoding::StopCheck = {
                let (token, range, calls) = (token.clone(), range.clone(), Arc::clone(&calls));
                let index = Arc::clone(&src);
                let gop_start = move |i: i64| {
                    usize::try_from(i).map_or(0, |u| index.demuxer.index().decode_start_index(u)) as i64
                };
                Arc::new(move || {
                    token.is_cancelled()
                        || (scrubbing
                            && gate.is_abandoned(media, &range, calls.load(Ordering::Relaxed) > 0, &gop_start))
                })
            };
            let result = src.stream_pictures(range.clone(), reduce, threaded, &stats, deliver, stop);
            let (calls, sent) = (calls.load(Ordering::Relaxed), sent.load(Ordering::Relaxed));
            let wanted_n = (range.end() - range.start() + 1) as usize;
            if calls != wanted_n || sent != calls {
                sq_core_time::milestones::note(&format!(
                    "job ended short: media {media} frames {range:?} handed over {calls} sent {sent} of {wanted_n} cancelled {} result {}",
                    token_c.is_cancelled(),
                    result.as_ref().map_or_else(|e| e.to_string(), |_| "ok".into())
                ));
            }
            if let Err(e) = result {
                finish.error = Some(format!("decode {name} {range:?}: {e}"));
            }
        });
    }

    /// A picture arrived from a lane.
    fn decoded(&mut self, key: Key, p: Picture, scale: DecodeScale) {
        if let Some((at, false)) = self.play_logged {
            self.play_logged = Some((at, true));
            sq_core_time::milestones::note(&format!(
                "play: first decode after Play at {:.0} ms (frame {}, divisor {}, proxy {})",
                at.elapsed().as_secs_f64() * 1e3,
                key.index,
                key.divisor,
                key.proxy
            ));
        }
        sq_core_time::milestones::mark(&format!("first frame decoded media {}", key.media));
        // What the decoder really produced decides, not what was asked at submit (a job queued before the scrub can run in
        // preview mode and one queued during it after the scrub ended): a Preview picture is kept only while scrubbing.
        // A picture dropped here was not delivered: its key stays in flight until the job's finish message, which asks
        // for it again when the monitor still wants it (`finished`). Freed here, nothing asked again: a scrub that ended
        // while the decode of its last frame ran left the paused monitor without a picture for good.
        if p.frame.quality() == DecodeQuality::Preview && !self.state.is_scrubbing() {
            return;
        }
        if scale != self.quality {
            return; // decoded for the quality before a change (the cache was dropped)
        }
        self.in_flight.remove(&key);
        self.opaque.insert((key.media, key.proxy), super::hidden_layers::is_opaque(p.frame.pixel_format));
        // A long-GOP decode delivers every picture from the keyframe on; composing for each one stalls the thread many
        // times per frame. Compose only when this picture is wanted or is nearer to a wanted one than anything cached.
        let useful = match &self.wanted {
            None => true,
            Some(w) => w.keys.iter().any(|wk| {
                if wk.media != key.media || wk.proxy != key.proxy {
                    return false;
                }
                if *wk == key {
                    return true;
                }
                let d = (key.index - wk.index).abs();
                !self
                    .cache
                    .keys()
                    .any(|c| c.media == wk.media && c.proxy == wk.proxy && (c.index - wk.index).abs() <= d)
            }),
        };
        // The paused playback picture (proxy) stands in for the original that is still decoding: show it on arrival.
        let useful = useful
            || (key.proxy
                && self
                    .wanted_requests
                    .iter()
                    .any(|l| self.play_key(l).is_some_and(|c| c.media == key.media && c.index == key.index)));
        if let Some(old) = self.cache.insert(key, p.clone()) {
            self.cache_bytes -= old.bytes;
        }
        self.cache_bytes += p.bytes;
        self.cache_generation += 1;
        if !useful {
            return;
        }
        // Scrubbing: the playhead moves every frame and composes then; an arrival only marks the picture (tick draws it
        // when the playhead stood still), so one frame never uploads and composes a 4K picture twice. Playing: the same,
        // the loop composes once per pass.
        self.compose_for_arrival();
    }

    /// A decode ended: keys it did not deliver are free to ask for again.
    fn finished(&mut self, keys: &[Key], error: Option<String>) {
        let left: Vec<Key> = keys.iter().copied().filter(|k| self.in_flight.contains(k)).collect();
        for k in &left {
            self.in_flight.remove(k);
        }
        let failed = error.is_some();
        if !left.is_empty() {
            let k = left[0];
            sq_core_time::milestones::note(&format!(
                "finished with {} key(s) undelivered ({}): first media {} frame {} divisor {} proxy {}{}",
                left.len(),
                if failed { "marked failed for 3 s" } else { "no error, free to ask again" },
                k.media,
                k.index,
                k.divisor,
                k.proxy,
                error.as_deref().map_or(String::new(), |e| format!(", error {e}"))
            ));
        }
        if let Some(e) = error {
            self.last_error = Some(e);
            let now = Instant::now();
            for k in &left {
                if !self.cache.contains_key(k) && !k.proxy {
                    self.failed_keys.insert(*k, now);
                }
            }
            self.compose();
        }
        // A scrub drops most of its queued decodes as stale (nothing delivered): refreshing for each one planned and composed
        // the frame again. Refresh only when a picture the monitor still wants is missing.
        let wants_missing = self.wanted.as_ref().is_none_or(|w| w.keys.iter().any(|k| left.contains(k)));
        if !left.is_empty() && (failed || !self.state.rate().is_paused() || wants_missing) {
            self.refresh();
        }
    }

    // MARK: Lanes

    /// One decoder over a file and where it reads. Two clips of one long-GOP file on screen at once each read on their own
    /// lane; on one decoder every frame would seek back to the other clip's GOP.
    /// The decoder for `k`: a lane not yet claimed in this frame that reads toward it, else a free lane (which seeks), else
    /// a new lane opened off the render thread (`None` until it is open; at most `MAX_LANES` per file). A prefetch picture
    /// that any lane already reads toward is left to it. Intra-only files read on one decoder.
    fn lane_for(
        &mut self,
        k: &Key,
        ahead: i64,
        claimed: &mut HashMap<Id, HashSet<usize>>,
        prefetching: bool,
    ) -> Option<Arc<MediaSource>> {
        if k.proxy {
            return self.proxy_sources.get(&k.media).cloned();
        }
        let base = Arc::clone(self.sources.get(&k.media)?);
        if !self.lanes.contains_key(&k.media) {
            self.lanes.insert(k.media, vec![Lane::new(Arc::clone(&base), self.refresh_count)]);
        }
        if self.intra_only(k.media, &base) {
            // One decoder serves every clip of the file; a prefetch of a file on screen would only decode twice.
            if prefetching && claimed.contains_key(&k.media) {
                return None;
            }
            claimed.entry(k.media).or_default().insert(0);
            return Some(base);
        }
        let taken = claimed.get(&k.media).cloned().unwrap_or_default();
        let refresh_count = self.refresh_count;
        let all = self.lanes.get_mut(&k.media)?;
        // A clip under a cover: nobody reads its lane on, so a free one that reaches the picture decodes it now.
        let unhides = prefetching
            && self.unhide_keys.contains(k)
            && all.iter().enumerate().any(|(i, l)| !taken.contains(&i) && l.reaches(k.index));
        if prefetching
            && !unhides
            && let Some(l) = all.iter_mut().find(|l| l.reaches(k.index))
        {
            // The lane warmed for a far cut stays open until the cut: unrefreshed it was closed as idle after ~90
            // refreshes, and the cut then seeked a cold decoder back to the sync sample (0.3-1.5 s on a 4K long-GOP file).
            l.used = refresh_count;
            if play_trace() {
                eprintln!(
                    "[play-trace] {:.3}s REFRESH lane {} (at {:?}) for cut-in frame {}",
                    trace_clock(),
                    l.source.id,
                    l.at,
                    k.index
                );
            }
            if let Some(t) = self.cut_in_times.get(k) {
                l.hold_until = l.hold_until.max(Some(*t));
            }
            // Claimed, so a farther cut's prefetch of this frame cannot pick it as "free" and seek it away from this cut.
            if let Some(i) = all.iter().position(|l| l.reaches(k.index)) {
                claimed.entry(k.media).or_default().insert(i);
            }
            return None;
        }
        let free: Vec<usize> = (0..all.len()).filter(|i| !taken.contains(i)).collect();
        let pick = free
            .iter()
            .copied()
            .find(|i| all[*i].reaches(k.index))
            .or_else(|| free.iter().copied().find(|i| all[*i].at.is_none()))
            // A prefetch never seeks a lane that is not its own (it would send the playhead's next miss back to the sync
            // sample): it opens a lane or waits.
            // ... except a lane nothing has read for a while while playing (a clip that ended): that one is nobody's, and
            // keeping it out left a second layer of the same file without a lane until `drop_idle_lanes` (lane 0 never).
            .or_else(|| {
                if !prefetching {
                    return free.first().copied();
                }
                let playing = !self.state.rate().is_paused();
                free.iter()
                    .copied()
                    .filter(|i| {
                        let l = &all[*i];
                        let wanted = self.prefetch_keys.iter().any(|w| w.media == k.media && l.reaches(w.index))
                            // shortcut: a hold past a loop wrap or a seek ends at the next 4 s window; the sampled keys cover those.
                            || hold_active(l.hold_until, self.position);
                        prefetch_may_take_lane(refresh_count - l.used, playing, wanted)
                    })
                    .max_by_key(|i| refresh_count - all[*i].used)
            });
        let Some(i) = pick else {
            if play_trace() && prefetching {
                let st: Vec<String> = all
                    .iter()
                    .map(|l| format!("(at {:?} to {} used {})", l.at, l.to, refresh_count - l.used))
                    .collect();
                sq_os::errln!(
                    "[play-trace] {:.3}s prefetch of {} finds no lane: taken {taken:?}, lanes {}",
                    trace_clock(),
                    k.index,
                    st.join(" ")
                );
            }
            // Every lane serves another picture of this frame: open one more; past the limit (or for a prefetch while one
            // opens) a current picture shares lane 0, which seeks but keeps the frame coming.
            if all.len() < MAX_LANES {
                self.open_lane(k.media);
                return None;
            }
            return if prefetching { None } else { Some(base) };
        };
        claimed.entry(k.media).or_default().insert(i);
        let seeks = !all[i].reaches(k.index);
        if seeks && play_trace() {
            let st: Vec<String> = all
                .iter()
                .map(|l| format!("(id {} at {:?} to {} idle {})", l.source.id, l.at, l.to, refresh_count - l.used))
                .collect();
            eprintln!(
                "[play-trace] {:.3}s lane {} SEEKS to {} (prefetch {prefetching}): taken {taken:?}, lanes {}",
                trace_clock(),
                all[i].source.id,
                k.index,
                st.join(" ")
            );
        }
        let lane = &mut all[i];
        if seeks {
            lane.to = k.index - 1; // this lane seeks
        }
        lane.at = Some(k.index);
        lane.to = lane.to.max((lane.source.frame_count() as i64 - 1).min(k.index + ahead));
        lane.used = refresh_count;
        if unhides && let Some(t) = self.cut_in_times.get(k) {
            lane.hold_until = lane.hold_until.max(Some(*t));
        }
        Some(Arc::clone(&lane.source))
    }

    fn open_lane(&mut self, media: Id) {
        let Some(path) = self.media_paths.get(&media).cloned() else { return };
        if !self.lane_opening.insert(media) {
            return;
        }
        self.spawn_open(media, path, true);
    }

    /// Every frame of the file decodes alone (ProRes, MJPEG): a jump costs one frame, one decoder serves all clips.
    fn intra_only(&mut self, media: Id, s: &MediaSource) -> bool {
        if let Some(v) = self.intra_files.get(&media) {
            return *v;
        }
        let v = s.demuxer.index().entries().iter().all(|e| e.is_sync);
        self.intra_files.insert(media, v);
        v
    }

    /// Closes extra lanes no frame used for about 90 refreshes (each holds a decoder with its threads and buffers).
    fn drop_idle_lanes(&mut self) {
        if !self.refresh_count.is_multiple_of(30) {
            return;
        }
        let now = self.refresh_count;
        let position = self.position;
        let mut graveyard = Vec::new();
        for all in self.lanes.values_mut().filter(|a| a.len() > 1) {
            let mut kept = Vec::new();
            for (n, l) in std::mem::take(all).into_iter().enumerate() {
                if n == 0 || keeps_lane(now - l.used, l.hold_until, position) {
                    kept.push(l);
                } else {
                    if play_trace() {
                        eprintln!(
                            "[play-trace] {:.3}s DROP idle lane {} at {:?} to {} idle {} hold_until {:?}",
                            trace_clock(),
                            l.source.id,
                            l.at,
                            l.to,
                            now - l.used,
                            l.hold_until
                        );
                    }
                    graveyard.push(l);
                }
            }
            *all = kept;
        }
        if !graveyard.is_empty() {
            // Closing a decoder takes 15-30 ms: not on the render thread.
            let _ = std::thread::Builder::new().name("sq-graveyard".into()).spawn(move || {
                sq_os::thread::set_current_thread_role(sq_os::thread::Role::Background);
                drop(graveyard);
            });
        }
    }

    /// Closes the decoders of files nothing needs, only where `deps.idle_decoders` is set (the program monitor): every opened
    /// file kept its decoder (4K software: threads, references and pictures in flight, about 250 MB) until the project closed,
    /// so a project played through grew with each clip (real project at 8 GB: 3 open decoders at Play, 11 after 22 s, 2 GB
    /// more). A file is needed while a layer wants it, a prefetch or a decode reaches it, a lane is held for a cut-in, or a
    /// clip of it shows up within `IDLE_MEDIA_LOOK_AHEAD` (a file with a cut ahead is never closed). Of the unneeded ones the
    /// `idle_decoders` most recent stay, the others close after `IDLE_MEDIA_MIN_AGE` of playing time (wall clock: `refresh`
    /// runs from several paths, so a count of refreshes is no time). A closed file opens again through `source`.
    fn close_idle_media(&mut self, wanted: &[Key]) {
        let Some(keep) = self.deps.idle_decoders else { return };
        let tick = Instant::now();
        // A long drag opens one file after the other, too.
        if self.state.rate().is_paused() && !self.state.is_scrubbing() {
            self.idle_clock.1 = None;
            return;
        }
        if let Some(last) = self.idle_clock.1 {
            self.idle_clock.0 += tick.saturating_duration_since(last).min(Duration::from_secs(1));
        }
        self.idle_clock.1 = Some(tick);
        let now = self.idle_clock.0;
        for k in wanted.iter().chain(&self.prefetch_keys).chain(self.in_flight.iter()).chain(self.cut_in_times.keys()) {
            self.needed_at.insert(k.media, now);
        }
        for (media, all) in &self.lanes {
            if all.iter().any(|l| hold_active(l.hold_until, self.position)) {
                self.needed_at.insert(*media, now);
            }
        }
        if now.saturating_sub(self.idle_checked) < super::memory_budget::IDLE_MEDIA_CHECK_EVERY {
            return;
        }
        self.idle_checked = now;
        let idle: Vec<(Id, Duration)> = self
            .sources
            .keys()
            .filter(|m| !self.opening.contains(m) && !self.lane_opening.contains(m))
            .map(|m| (*m, now.saturating_sub(*self.needed_at.entry(*m).or_insert(now))))
            .filter(|(_, age)| !age.is_zero())
            .collect();
        if idle.is_empty() {
            return;
        }
        let ahead = self.media_ahead(super::memory_budget::IDLE_MEDIA_LOOK_AHEAD.as_secs());
        let doomed =
            super::memory_budget::media_to_close(&idle, &ahead, keep, super::memory_budget::IDLE_MEDIA_MIN_AGE);
        if doomed.is_empty() {
            return;
        }
        let mut graveyard = Vec::new();
        for m in doomed {
            graveyard.extend(self.sources.remove(&m));
            graveyard.extend(self.lanes.remove(&m).into_iter().flatten().map(|l| l.source));
            self.needed_at.remove(&m);
        }
        let _ = std::thread::Builder::new().name("sq-graveyard".into()).spawn(move || {
            sq_os::thread::set_current_thread_role(sq_os::thread::Role::Background);
            drop(graveyard);
        });
    }

    /// The files of the video clips on screen in each of the next `seconds` timeline seconds (at the playing speed, past a
    /// loop's end wrapped to its start): what must not be closed.
    fn media_ahead(&mut self, seconds: u64) -> HashSet<Id> {
        let fd = self.timeline.frame_duration();
        let speed = f64::from(self.state.rate().num()) / f64::from(self.state.rate().den());
        let mut media = HashSet::new();
        for s in 0..=seconds {
            let frames = (s as f64 * speed.abs() * fd.timescale() as f64 / fd.value() as f64).round() as i64;
            let mut t = if speed < 0.0 { self.position - fd * frames } else { self.position + fd * frames };
            if let Some(r) = self.loop_region()
                && r.contains(self.position)
            {
                t = wrapped(t, r);
            }
            if t < Time::ZERO {
                continue;
            }
            for l in self.layers_at(t) {
                if l.generator.is_none()
                    && let Some(k) = self.peek_key(&l)
                {
                    media.insert(k.media);
                }
            }
        }
        media
    }

    // MARK: Scrub fill

    /// The pictures a resting playhead may fill the cache with, nearest first, in the direction it moved first: the
    /// missing frames of `position - FILL_BEHIND ..= position + FILL_AHEAD` (the longer side is the scrub direction).
    fn fill_keys(&self, key: &Key, max_index: i64) -> Vec<Key> {
        let (ahead, behind) =
            if self.scrub_direction >= 0 { (FILL_AHEAD, FILL_BEHIND) } else { (FILL_BEHIND, FILL_AHEAD) };
        let lo = (key.index - behind).max(0);
        let hi = (key.index + ahead).min(max_index);
        let mut keys: Vec<Key> = (lo..=hi).filter(|i| *i != key.index).map(|i| Key { index: i, ..*key }).collect();
        keys.sort_by_key(|k| ((k.index - key.index).abs(), k.index));
        keys
    }

    /// While paused (also between scrub steps): once the frame on screen is settled, one decode per tick fills the cache
    /// around the playhead (ahead and behind, `FILL_*`), a chunk of at most `FILL_CHUNK` frames. A long-GOP decode
    /// starts at the keyframe and keeps every picture it passes, so a step back or a drag over the same stretch finds its
    /// pictures cached. The next playhead position makes queued fills stale (the want gate); the cache trim drops the
    /// farthest pictures first, and no fill runs once the cache holds three quarters of its budget.
    fn fill_step(&mut self) {
        let settled = self.shown.is_some()
            && self.shown == self.wanted
            && self.in_flight.is_empty()
            && self.opening.is_empty()
            && self.lane_opening.is_empty();
        // `SQ_SCRUB_FILL=0` turns the fill off (A/B in the engine benchmark).
        if !self.fill_enabled || !settled || self.cache_bytes > self.frame_cache_bytes / 4 * 3 {
            return;
        }
        let Some(w) = self.wanted.clone() else { return };
        let mut claimed: HashMap<Id, HashSet<usize>> = HashMap::new();
        for key in w.keys.iter().filter(|k| !k.proxy) {
            let Some(src) = self.sources.get(&key.media).cloned() else { continue };
            let missing: Vec<Key> = self
                .fill_keys(key, src.frame_count() as i64 - 1)
                .into_iter()
                .filter(|k| !self.cache.contains_key(k) && !self.in_flight.contains(k) && !self.has_failed(k))
                .collect();
            let Some(first) = missing.first() else { continue };
            // The run of missing frames around the nearest one, capped; frames behind the playhead are decoded forward from
            // their start, so the run is asked from its lowest index.
            let side = if first.index < key.index { -1 } else { 1 };
            let run: Vec<i64> = missing.iter().map(|k| k.index).filter(|i| (i < &key.index) == (side < 0)).collect();
            let (lo, hi) =
                (run.iter().copied().min().unwrap_or(first.index), run.iter().copied().max().unwrap_or(first.index));
            let (lo, hi) =
                if side < 0 { ((hi - FILL_CHUNK + 1).max(lo), hi) } else { (lo, (lo + FILL_CHUNK - 1).min(hi)) };
            let span: Vec<Key> = (lo..=hi).map(|i| Key { index: i, ..*key }).collect();
            self.want_gate.extend(&span);
            self.fill_request(key, lo, hi, &mut claimed);
            return; // one decode per tick
        }
    }

    fn fill_request(&mut self, key: &Key, lo: i64, hi: i64, claimed: &mut HashMap<Id, HashSet<usize>>) {
        let start = Key { index: lo, ..*key };
        self.request(start, hi - lo, claimed, false);
    }

    // MARK: Warm-up

    /// While playing, the LUTs of the picture now and in a second are looked at and loaded in the background, four times a
    /// second: the render thread takes what is there (`pipeline_playing`), and an edited LUT file still shows.
    fn warm_luts(&mut self) {
        let Some(resolver) = self.deps.color.clone() else { return };
        let now = Instant::now();
        if self.luts_warmed.is_some_and(|t| now - t < Duration::from_millis(250)) {
            return;
        }
        self.luts_warmed = Some(now);
        let rate = self.state.rate();
        let fd = self.timeline.frame_duration();
        let speed = rate.num() as f64 / rate.den().max(1) as f64;
        let second = (fd.timescale() as f64 / fd.value().max(1) as f64 * speed).round() as i64;
        let region = self.loop_region().filter(|r| r.contains(self.position));
        let soon = self.position + fd * second;
        let layers = self.layers_at(region.map_or(soon, |r| wrapped(soon, r)));
        let pairs: Vec<_> = self
            .wanted_requests
            .iter()
            .chain(&layers)
            .filter(|l| l.generator.is_none())
            .map(|l| (l.color.clone(), l.media))
            .collect();
        resolver.warm(&pairs);
    }

    /// Decoder warm-up while paused: after the playhead rests 0.1 s, the layers at it decode their first playback frames
    /// (playback divisor), one layer per 80 ms once the last decode is done, so a play right after an open finds the
    /// decoders open, positioned and ahead instead of six 4K decoders starting at once.
    fn warm_step(&mut self) {
        let now = Instant::now();
        let settled = self.shown.is_some()
            && self.shown == self.wanted
            && self.in_flight.is_empty()
            && self.opening.is_empty()
            && self.lane_opening.is_empty();
        if !settled {
            return;
        }
        if self.warm_position != Some(self.position) {
            self.warm_position = Some(self.position);
            self.warm_since = Some(now);
            self.warm_queue.clear();
            self.warm_cut_passes = 0;
            return;
        }
        if self.warm_since.is_some_and(|s| now - s >= Duration::from_millis(100)) {
            self.warm_since = None;
            self.transition(Event::BeginWarm);
            let layers = self.wanted_requests.clone();
            let warm: Vec<Option<Key>> = layers.iter().map(|l| self.key_for(l)).collect();
            self.transition(Event::EndWarm);
            // A layer a Play reads from its proxy warms that decoder, not the original's reduced one.
            let keys: Vec<Key> =
                layers.iter().zip(warm).filter_map(|(l, k)| k.map(|k| self.play_key(l).unwrap_or(k))).collect();
            // The titles, shapes and Lottie clips of the first second of a play are drawn now (off the render thread), so
            // the first frames of a play do not draw them inside the composite (22-46 ms at 0.57 s and 4.4 s, perf/night).
            let fd = self.timeline.frame_duration();
            for seconds in super::power_policy::START_WARM_SECONDS {
                let t = (self.position + fd * (seconds * fd.timescale() as f64 / fd.value() as f64).round() as i64)
                    .snapped(fd);
                for l in self.layers_at(t) {
                    if l.generator.is_some() {
                        self.warm_generator(&l, t);
                    }
                }
            }
            // The grades of these layers (LUT files read, first-use setup) are assembled off the render thread now, so the
            // first play frame finds them served. The clips of the next 12 s too: a cut during play must not stall.
            if let Some(resolver) = self.deps.color.clone() {
                let fd = self.timeline.frame_duration();
                let mut ahead = layers.clone();
                let mut seen: HashSet<Id> = layers.iter().map(|l| l.clip).collect();
                for half in 1..=24i64 {
                    let step = (half as f64 * 0.5 * fd.timescale() as f64 / fd.value() as f64).round() as i64;
                    let t = (self.position + fd * step).snapped(fd);
                    for l in self.layers_at(t) {
                        if l.generator.is_none() && seen.insert(l.clip) {
                            ahead.push(l);
                        }
                    }
                }
                let pairs: Vec<_> =
                    ahead.iter().filter(|l| l.generator.is_none()).map(|l| (l.color.clone(), l.media)).collect();
                resolver.warm(&pairs);
            }
            let mut seen = HashSet::new();
            self.warm_queue = keys.into_iter().filter(|k| seen.insert(*k)).collect();
        }
        if self.warm_queue.is_empty()
            && self.warm_cut_passes < WARM_CUT_PASSES
            && now - self.warm_last >= Duration::from_millis(80)
        {
            self.warm_last = now;
            self.warm_cut_passes += 1;
            let layers = self.wanted_requests.clone();
            let keys: Vec<Key> = layers.iter().filter_map(|l| self.key_for(l)).collect();
            self.warm_cut_ins(&keys);
            return;
        }
        if self.warm_queue.is_empty() || now - self.warm_last < Duration::from_millis(80) {
            return;
        }
        self.warm_last = now;
        let k = self.warm_queue.remove(0);
        let mut claimed = HashMap::new();
        self.transition(Event::BeginWarm);
        self.request(k, 8, &mut claimed, false);
        self.transition(Event::EndWarm);
    }

    // MARK: Compose

    /// How many textures for finished composites the compositor keeps (tests).
    #[cfg(test)]
    pub(crate) fn output_textures(&mut self) -> usize {
        self.compositor.ready_mut().map_or(0, |c| c.output_textures())
    }

    /// Creates the compositor once. A failure is final, kept as `compositor_failure` (the monitor shows it) and also
    /// reported as `last_error`; the picture stays empty, but never silently.
    pub(crate) fn ensure_compositor(&mut self, make: impl FnOnce() -> Result<ProgramCompositor, String>) {
        if !self.compositor.needs_creation() {
            return;
        }
        sq_core_time::milestones::mark("compositor creation start");
        let made = make();
        sq_core_time::milestones::mark("compositor created");
        self.compositor.settle(made);
        if let Some(e) = self.compositor.failure() {
            self.last_error = Some(format!("compositor: {e}"));
        }
    }

    /// Why the picture cannot be drawn (the compositor could not be created), or `None`.
    pub fn compositor_failure(&self) -> Option<&str> {
        self.compositor.failure()
    }

    /// The decoded picture for `k`, or the same frame of the same file at another size (play start after a paused
    /// full-detail frame, a divisor change). While playing (`stand_in`), a frame still decoding shows the nearest decoded
    /// one of the same file (at most `STAND_IN_REACH` frames away) instead of nothing, and the exact picture replaces it on
    /// arrival (`shown_exact`).
    /// Returns the key of the picture handed out: a stand-in or another size is drawn (and its planes cached) as what it is,
    /// never under the wanted key (the exact picture would reuse the stand-in's planes).
    fn picture_for(&self, k: &Key, stand_in: bool) -> Option<(Key, Picture)> {
        if let Some(p) = self.cache.get(k) {
            return Some((*k, p.clone()));
        }
        if let Some((c, p)) = self
            .cache
            .iter()
            .filter(|(c, _)| c.media == k.media && c.index == k.index && c.proxy == k.proxy)
            .min_by_key(|(c, _)| c.divisor)
        {
            return Some((*c, p.clone()));
        }
        if stand_in
            && !k.proxy
            && self.state.rate().is_paused()
            && !self.state.is_scrubbing()
            && let Some((c, p)) = self
                .cache
                .iter()
                .filter(|(c, _)| c.media == k.media && c.index == k.index && c.proxy)
                .min_by_key(|(c, _)| c.divisor)
        {
            // A paused seek: the frame's proxy picture (what a Play reads) shows while the original decodes.
            return Some((*c, p.clone()));
        }
        if !(stand_in && (!self.state.rate().is_paused() || self.state.is_scrubbing())) {
            // A paused jump (click on the ruler) shows the key picture while the exact frame decodes.
            return if stand_in { self.strip_picture(k, None) } else { None };
        }
        let near: Vec<(&Key, &Picture)> = self
            .cache
            .iter()
            .filter(|(c, _)| c.media == k.media && c.proxy == k.proxy && (c.index - k.index).abs() <= STAND_IN_REACH)
            .collect();
        let forward = self.state.rate().num() >= 0;
        let floor = self.played_through.floor(k.media, k.index);
        let index =
            stand_in_index(near.iter().map(|(c, _)| c.index), k.index, self.state.is_scrubbing(), forward, floor);
        if self.state.is_scrubbing()
            && let Some(hit) = self.strip_picture(k, Some(index))
        {
            return Some(hit);
        }
        let index = index?;
        near.into_iter().filter(|(c, _)| c.index == index).min_by_key(|(c, _)| c.divisor).map(|(c, p)| (*c, p.clone()))
    }

    /// The key picture of the GOP of `k` from the strip when `strip_applies`: `nearest` is the nearest decoded frame while
    /// scrubbing, `None` outside a scrub (paused).
    fn strip_picture(&self, k: &Key, nearest: Option<Option<i64>>) -> Option<(Key, Picture)> {
        if k.proxy || !self.state.rate().is_paused() {
            return None;
        }
        let base = self.sources.get(&k.media)?;
        let gop = base.demuxer.index().decode_start_index(usize::try_from(k.index).unwrap_or(0)) as i64;
        let in_gop = || {
            let idx = base.demuxer.index();
            self.cache.keys().any(|c| {
                c.media == k.media
                    && c.proxy == k.proxy
                    && idx.decode_start_index(usize::try_from(c.index).unwrap_or(0)) as i64 == gop
            })
        };
        let scrubbing = nearest.is_some();
        if !key_strip::strip_applies(scrubbing, nearest.flatten(), k.index, gop, !scrubbing && in_gop()) {
            return None;
        }
        let p = self.strip.get(k.media, gop)?;
        Some((Key { media: k.media, index: gop, proxy: false, divisor: STRIP_DIVISOR }, p))
    }

    /// Idle (nothing plays, scrubs or decodes): decodes the next key picture of a software 4K clip near the playhead into the
    /// strip, one job at a time per media, held back by the process-wide activity check while anything plays or scrubs.
    // shortcut: only clips whose decoder is open (shown since the media was opened) get a strip, within a minute of the playhead;
    // upgrade with an opener of its own when jumps to clips never shown matter.
    fn fill_strip(&mut self) {
        if !self.state.rate().is_paused()
            || self.state.is_scrubbing()
            || self.state.is_warming()
            || !self.in_flight.is_empty()
            || PlayActivity::shared().is_busy()
        {
            return;
        }
        let window = Time::seconds(60);
        let (from, to) = (self.position - window, self.position + window);
        let mut clips: Vec<(Id, TimeRange, TimeRange)> = Vec::new(); // media, timeline range, source range
        for t in self.timeline.tracks.iter().filter(|t| t.kind == sq_core_model::TrackKind::Video) {
            for c in t.clips().iter().filter(|c| c.generator.is_none() && !c.is_still && c.sequence.is_none()) {
                let r = c.timeline();
                if r.end() >= from && r.start <= to {
                    clips.push((c.media, r, c.source));
                }
            }
        }
        let mut seen: HashSet<Id> = HashSet::new();
        for (media, r, source) in &clips {
            if !seen.insert(*media) {
                continue;
            }
            let Some(src) = self.sources.get(media).cloned() else { continue };
            // The used source frame ranges of the media: a clip added or a trim that reaches further plans again.
            let mut ranges: Vec<(i64, i64)> = clips
                .iter()
                .filter(|(m, _, _)| m == media)
                .map(|(_, _, s)| (src.frame_index(s.start), src.frame_index(s.start + s.duration)))
                .collect();
            ranges.sort_unstable();
            ranges.dedup();
            if self.strip.needs_plan(*media, &ranges) {
                if !key_strip::wants_strip(src.decoder.is_hardware(), src.info.width) {
                    self.strip.skip(*media);
                    continue;
                }
                let index = src.demuxer.index();
                let mut gops: Vec<i64> = Vec::new();
                for (a, b) in &ranges {
                    gops.extend(key_strip::gop_starts(*a, *b, |i| index.decode_start_index(i as usize) as i64));
                }
                gops.sort_unstable();
                gops.dedup();
                self.strip.plan(*media, ranges, gops);
            }
            let here = if r.start <= self.position && self.position <= r.end() {
                src.frame_index(source.start + (self.position - r.start))
            } else {
                src.frame_index(source.start)
            };
            self.strip.set_focus(*media, here);
            // Only a media that is filling is asked; a skipped or finished one never holds up the next.
            if let Some((gop, generation)) = self.strip.next_to_decode(*media) {
                self.submit_strip_job(&src, *media, gop, generation);
                return;
            }
        }
    }

    fn submit_strip_job(&self, src: &Arc<MediaSource>, media: Id, gop: i64, generation: u64) {
        let (tx, stats, src) = (self.tx.clone(), Arc::clone(&self.stats), Arc::clone(src));
        self.pool.submit_with(src.id, false, move || {
            let busy = || PlayActivity::shared().is_busy();
            let got: Arc<Mutex<Option<Picture>>> = Arc::default();
            let outcome = if busy() {
                StripOutcome::Busy
            } else {
                let deliver: Arc<dyn Fn(i64, Picture) + Send + Sync> = {
                    let got = Arc::clone(&got);
                    Arc::new(move |_, p| *got.lock().unwrap_or_else(PoisonError::into_inner) = Some(p))
                };
                let stop: sq_media::video_decoding::StopCheck = Arc::new(busy);
                let result = src.stream_pictures(gop..=gop, STRIP_DIVISOR, false, &stats, deliver, stop);
                let picture = got.lock().unwrap_or_else(PoisonError::into_inner).take();
                match (picture, result) {
                    (Some(p), _) => StripOutcome::Done(p),
                    (None, _) if busy() => StripOutcome::Busy,
                    _ => StripOutcome::Failed,
                }
            };
            let _ = tx.send(Msg::Strip { media, gop, generation, outcome });
        });
    }

    fn caption_layers(&self) -> Vec<caption_plan::CaptionLayerRequest> {
        self.caption_layers_at(self.position)
    }

    fn caption_layers_at(&self, position: Time) -> Vec<caption_plan::CaptionLayerRequest> {
        let Some(planner) = &self.deps.planner else { return Vec::new() };
        if !self.shows_captions || self.timeline.caption_tracks.is_empty() {
            return Vec::new();
        }
        let slots = self.captions.slots(position);
        if slots.is_empty() {
            return Vec::new();
        }
        let previewed = self.look_preview.as_ref().and_then(|p| planner.previewed(p));
        let planner = previewed.as_ref().unwrap_or(planner);
        caption_plan::layers(&self.timeline, &slots, position, planner.as_ref(), self.state.rate().num() >= 0)
    }

    /// The frame on the monitor was not drawn with a stabilized layer's own smoothing and that is ready now: it must be drawn
    /// again (the analysis observer calls `compose`, which would otherwise find the frame already shown).
    fn own_smoothing_arrived(&self) -> bool {
        let Some(hook) = self.deps.gyro.as_ref().filter(|h| !h.wait) else { return false };
        self.gyro_redraw
            .iter()
            .any(|(p, o)| hook.maps.readiness(p, o, Duration::ZERO) == sq_render::program::GyroReadiness::Ready)
    }

    /// Draws the wanted frame once all its pictures are decoded (and no file it needs is still opening).
    fn compose(&mut self) {
        self.compose_calls += 1;
        self.compose_pending = false;
        self.compose_retry = false;
        let Some(want) = self.wanted.clone() else { return };
        if self.shown.as_ref() == Some(&want) && self.shown_exact && !self.own_smoothing_arrived() {
            return;
        }
        // The cover got or lost its picture since the frame was planned: plan it again.
        if !self.replanning && self.hidden_in(&self.all_requests, true) != self.hidden {
            self.replanning = true;
            self.refresh();
            self.replanning = false;
            return;
        }
        if !want.keys.iter().all(|k| self.picture_for(k, true).is_some() || self.has_failed(k)) {
            return;
        }
        if !self.opening.is_empty() && self.wanted_requests.iter().any(|r| self.opening.contains(&r.media)) {
            return;
        }
        // A stabilized layer is never drawn unwarped while its data loads: nothing new is drawn (the last picture stays), the
        // clock stays held, and the engine's observer composes again when the analysis moved on.
        self.gyro_waiting = false;
        let mut redraw = Vec::new();
        self.gyro_maps.clear();
        let mut map_missing = false;
        if let Some(hook) = self.deps.gyro.as_ref().filter(|h| !h.wait) {
            let mut asked: Vec<Id> = Vec::new();
            let mut waits_for = None;
            let now = Instant::now();
            for l in &self.wanted_requests {
                let (Some(o), Some(path)) = (&l.gyro, self.media_paths.get(&l.media)) else { continue };
                asked.push(l.clip);
                let gate = self.gyro_watch.check(hook, l.clip, path, o, now);
                let used = match &gate {
                    super::gyro_gate::GyroGate::Go => Some(o),
                    super::gyro_gate::GyroGate::StandIn(older) => Some(older),
                    super::gyro_gate::GyroGate::Wait | super::gyro_gate::GyroGate::Failed(_) => None,
                };
                // The picture's own map, never computed here: until the map thread has it the last picture stays.
                if let Some((used, (_, pic))) =
                    used.zip(self.peek_key(l).filter(|k| !self.has_failed(k)).and_then(|k| self.picture_for(&k, true)))
                {
                    let ts = sq_core_masks::GyroflowOptions::timestamp_microseconds(pic.frame.presentation_time);
                    match hook.maps.map(path, used, ts, false) {
                        Some(m) => self.gyro_maps.push((l.clip, ts, m)),
                        None => {
                            if play_trace() && self.gyro_map_missing.is_none() && !map_missing {
                                sq_os::errln!("[play-trace] {:.3}s stabilizer map late: {path} {ts}", trace_clock());
                            }
                            map_missing = true;
                        }
                    }
                }
                match gate {
                    super::gyro_gate::GyroGate::Go => {}
                    super::gyro_gate::GyroGate::StandIn(_) => {
                        redraw.push((path.clone(), *o));
                        hook.maps.prioritize(path, o);
                    }
                    super::gyro_gate::GyroGate::Wait => {
                        self.gyro_waiting = true;
                        waits_for = Some(path);
                        hook.maps.prioritize(path, o); // the picture waits for this one
                    }
                    super::gyro_gate::GyroGate::Failed(why) => {
                        redraw.push((path.clone(), *o));
                        *self.gyro_failed.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(format!("Stabilizer: {path}: {why}"));
                    }
                }
            }
            self.gyro_watch.retain_shown(&asked);
            self.gyro_map_missing = map_missing.then(|| self.gyro_map_missing.unwrap_or(now));
            if self.gyro_waiting || map_missing {
                self.gyro_waiting = true;
                let missing = self.gyro_map_missing.map(|t| now.duration_since(t));
                let waited = asked.iter().filter_map(|c| self.gyro_watch.waited(*c)).chain(missing).max();
                let waited = waited.unwrap_or_default();
                if let Some(path) = waits_for.filter(|_| waited >= super::gyro_gate::GYRO_FIRST_WAIT) {
                    self.last_error = Some(format!("Stabilizer: {path}: still analysing, the picture waits for it"));
                }
                self.hold_clock_for_gyro(waited);
                self.compose_retry = true; // look again next tick
                return;
            }
        }
        self.gyro_redraw = redraw;
        let captions = self.caption_layers();
        let has_generator = self.wanted_requests.iter().any(|r| r.generator.is_some());
        if want.keys.is_empty() && !self.shows_transparency_grid && captions.is_empty() && !has_generator {
            self.display(None, None, &want);
            return;
        }
        let Some(gpu) = self.deps.gpu.clone() else {
            // Headless: nothing to draw on; the frame counts as shown so the clock and statistics keep running.
            self.display(None, None, &want);
            return;
        };
        self.ensure_compositor(|| ProgramCompositor::new(&gpu).map_err(|e| e.to_string()));
        let Some(mut comp) = self.compositor.take() else {
            self.display(None, None, &want);
            return;
        };
        let traced = super::frame_trace::enabled().then(Instant::now);
        let result = self.render_with(&mut comp, &captions);
        match self.gyro_failed.lock().unwrap_or_else(PoisonError::into_inner).take() {
            Some(w) => self.last_error = Some(w),
            None if self.last_error.as_deref().is_some_and(|e| e.starts_with("Stabilizer: ")) => self.last_error = None,
            None => {}
        }
        super::frame_trace::note_wanted(want.keys.len());
        if let Some(t) = traced {
            super::frame_trace::note_compose(t.elapsed().as_secs_f64() * 1e3);
        }
        self.compositor.give_back(comp);
        match result {
            Ok((frame, linear, ms, scaled)) => {
                self.shown_scaled = scaled;
                sq_core_time::milestones::mark("first composite done");
                if !self.state.rate().is_paused() {
                    self.compose_sum += ms;
                    self.compose_count += 1;
                    self.stats.add(Stage::Compose, ms, 1);
                    self.stats.frame(want.keys.len(), 0);
                    self.stats.av_drift(self.deps.clock.now(), self.position);
                    let forward = self.state.rate().num() >= 0;
                    for k in &want.keys {
                        if let Some((drawn, _)) = self.picture_for(k, true) {
                            self.played_through.note(k.media, drawn.index, forward);
                        }
                    }
                }
                self.display(Some(frame), Some(linear), &want);
                if !self.state.rate().is_paused() {
                    self.draw_ahead();
                }
            }
            // Dropped, not failed: the GPU still runs two earlier frames. The frame position that never shows counts as
            // skipped, and the wanted frame is composited again on the next loop.
            Err(ProgramError::GpuBusy) => {
                self.compose_retry = true;
                if !self.state.rate().is_paused() {
                    self.stats.add(Stage::GpuBusy, GPU_WAIT_PLAYING.as_secs_f64() * 1e3, 1);
                }
            }
            Err(e) => self.last_error = Some(format!("compose: {e}")),
        }
    }

    /// Announces the drawn layers and captions of the coming frames (`RasterProvider::prepare`), a few per composite, so
    /// their pictures are finished on worker threads before a composite asks for them.
    fn draw_ahead(&self) {
        let Some(rasters) = self.deps.rasters.as_ref() else { return };
        let fd = self.timeline.frame_duration();
        let rate = if self.state.rate().is_paused() { PlaybackRate::FORWARD } else { self.state.rate() };
        let here = self.position.frame_index(fd);
        let direction = if rate.num() < 0 { -1 } else { 1 };
        for step in rasters.ahead_steps(here, rate) {
            let mut t = self.position + fd * (direction * step);
            // Past the end of a loop comes its start; nothing past the timeline or the play range.
            match self.loop_region() {
                Some(r) if r.contains(self.position) => t = wrapped(t, r),
                _ if self.play_range.is_some_and(|r| !r.contains(t)) => continue,
                _ => {}
            }
            if t < Time::ZERO || t >= self.timeline.duration() {
                continue;
            }
            let mut layers = self.layers_at(t);
            layers.retain(|l| l.generator.is_some());
            for l in &mut layers {
                l.clip_duration = l.clip_duration.or_else(|| self.clip_length(l.clip));
            }
            rasters.prepare(layers, self.caption_layers_at(t), &self.timeline.format, here + direction * step);
        }
    }

    fn render_with(
        &self,
        comp: &mut ProgramCompositor,
        captions: &[caption_plan::CaptionLayerRequest],
    ) -> Result<(sq_gpu::frames::GpuTexture, sq_gpu::frames::GpuTexture, f64, bool), sq_render::program::ProgramError>
    {
        // `cp_pre_render_ms` (SQ_BENCH_CSV): everything from here to the start of `render`, caption rasters and layer sources included.
        let traced = super::frame_trace::enabled().then(Instant::now);
        let preview_playing = !self.state.rate().is_paused() && !self.state.is_scrubbing();
        // Playing: compose at the monitor's pixel size when it is smaller (preview_size); everything else at full size.
        let shown = if preview_playing {
            sq_core_effects::playback_blur::playback_requests(
                &self.wanted_requests,
                &self.timeline.format,
                self.view_px,
            )
        } else {
            std::borrow::Cow::Borrowed(self.wanted_requests.as_slice())
        };
        let thinned = matches!(shown, std::borrow::Cow::Owned(_));
        let preview =
            super::preview_size::plan(&shown, &self.timeline.format, self.view_px, self.quality, preview_playing);
        // Also in a canvas of the full size a 4K clip on a 1080p sequence is worked on at the size it is shown at.
        let at_shown_size = preview.is_some() || (preview_playing && self.view_px.is_some());
        // `format`: what the rasters are drawn for (always the sequence size); `canvas`: what the compositor draws at.
        let format = self.timeline.format.clone();
        let (canvas, requests, factor) = match &preview {
            Some(p) => (p.format.clone(), p.requests.as_slice(), p.factor),
            None => (format.clone(), &*shown, 1.0),
        };
        let originals = &*shown;
        let resolver = self.deps.color.clone();
        // Paused: the exact grade, its LUT files looked at. Playing: what the background has loaded.
        let pipeline = |color: &ClipColor, media: Id, owner: Id| {
            let r = resolver.as_ref()?;
            if preview_playing {
                r.pipeline_playing(color, media, Some(owner))
            } else {
                r.pipeline_blocking(color, media, Some(owner))
            }
        };
        let graded = |l: &LayerRequest| pipeline(&l.color, l.media, l.clip);
        // Before: the bypassed clips ungraded; Split: graded, the ungraded composite over the left half.
        let bypass = self.color_bypass.clone();
        let ungraded = |l: &LayerRequest| match bypass.as_ref().and_then(|b| b.ungraded(l.clip, &l.color)) {
            Some((color, owner)) => pipeline(&color, l.media, owner),
            None => graded(l),
        };
        let split = bypass.as_ref().is_some_and(ColorBypass::is_split);
        let grade: &dyn Fn(&LayerRequest) -> Option<Arc<sq_render::color::pipeline::ColorPipeline>> =
            if bypass.is_none() || split { &graded } else { &ungraded };
        let columns = u32::try_from(ColorBypass::split_width(canvas.width)).unwrap_or(0); // of the composed canvas
        let rasters = self.deps.rasters.clone();
        let source = |l: &LayerRequest| -> LayerSource {
            if l.generator.is_some() {
                // A scaled preview draws the raster for the sequence-size request (text layout and size are in sequence
                // px) and scales the finished picture's placement (`preview_size::scale_raster`).
                let l = if factor < 1.0 {
                    originals.iter().find(|o| o.clip == l.clip && o.local_time == l.local_time).unwrap_or(l)
                } else {
                    l
                };
                // A plain text clip's animations need its length (the out phase); only graphics layers carry it.
                let mut sized;
                let l = if l.clip_duration.is_none() {
                    sized = l.clone();
                    sized.clip_duration = self.clip_length(l.clip);
                    &sized
                } else {
                    l
                };
                // A Look hover preview swaps the text drawn (display only).
                let mut previewed;
                let l = match (&l.generator, &self.look_preview) {
                    (Some(g), Some(preview)) => {
                        let container = l.groups.last().map_or(l.clip, |g| g.clip);
                        let to = LookPreview::text(Some(preview), g, container, l.clip);
                        if to == g {
                            l
                        } else {
                            previewed = l.clone();
                            previewed.generator = Some(to.clone());
                            &previewed
                        }
                    }
                    _ => l,
                };
                let Some(p) = rasters.as_ref() else { return LayerSource::Hidden };
                let t = timing::sub_start();
                let raster = if preview_playing { p.layer_playing(l, &format) } else { p.layer(l, &format) };
                timing::sub_add(timing::Sub::Raster, t);
                return match raster {
                    Some(r) => LayerSource::Raster(super::preview_size::scale_raster(r, factor)),
                    None if p.is_offline(l, &format) => LayerSource::Offline,
                    None => LayerSource::Hidden,
                };
            }
            let missing = || {
                if self.open_failed.contains_key(&l.media) || !self.media_paths.contains_key(&l.media) {
                    LayerSource::Offline
                } else {
                    LayerSource::Hidden
                }
            };
            let t = timing::sub_start();
            let Some(k) = self.peek_key(l) else { return missing() };
            let picture_span = sq_os::trace::span("render", "source picture_for");
            let found = self.picture_for(&k, true);
            drop(picture_span);
            timing::sub_add(timing::Sub::Picture, t);
            let (Some((shown, pic)), Some(src)) = (found, self.sources.get(&k.media)) else {
                return missing();
            };
            // Gyroflow Stabilizer: the decoded frame is warped by the camera's gyro data before anything else (the same call
            // for export; a proxy frame is warped with the original's gyro data, the map is normalized).
            let t = timing::sub_start();
            let _gyro_span = l.gyro.is_some().then(|| sq_os::trace::span("render", "source gyro map"));
            let gyro = l.gyro.as_ref().and_then(|o| {
                let hook = self.deps.gyro.as_ref()?;
                let path = self.media_paths.get(&l.media)?;
                let ts = sq_core_masks::GyroflowOptions::timestamp_microseconds(pic.frame.presentation_time);
                if !hook.wait {
                    // The gate found it just now; none = the clip cannot be analysed and shows its original.
                    let found = self.gyro_maps.iter().find(|(c, t, _)| *c == l.clip && *t == ts);
                    return found.map(|(_, _, m)| Arc::clone(m));
                }
                match super::gyro_gate::gyro_outcome(hook, path, o, ts) {
                    super::gyro_gate::GyroOutcome::Warped(m) => Some(m),
                    super::gyro_gate::GyroOutcome::Original => None,
                }
            });
            timing::sub_add(timing::Sub::Gyro, t);
            LayerSource::Media(Source {
                media: shown.media,
                index: shown.index,
                gyro,
                frame: pic.frame,
                info: src.info.clone(),
                proxy: shown.proxy,
                divisor: shown.divisor,
            })
        };
        let caption_rasters: Vec<_> = rasters
            .as_ref()
            .map(|p| {
                captions
                    .iter()
                    .filter_map(|c| if preview_playing { p.caption_playing(c, &format) } else { p.caption(c, &format) })
                    .map(|r| super::preview_size::scale_raster(r, factor))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(t) = traced {
            super::frame_trace::note_pre_render(t.elapsed().as_secs_f64() * 1e3);
        }
        // Playing drops a frame the GPU cannot take yet; a paused picture and every export frame wait for it.
        let playing = !self.state.rate().is_paused();
        // A paused picture on a GPU that stopped answering waits up to 30 s: a Stop or Seek queued meanwhile ends that wait
        // (the frame is drawn again after the command). Playing waits 8 ms at most, so it needs no such look.
        let shared = Arc::clone(&self.shared);
        let abandon_wait: Option<Arc<dyn Fn() -> bool + Send + Sync>> =
            (!playing).then(|| Arc::new(move || shared.command_waiting()) as _);
        let options = RenderOptions {
            preview: at_shown_size,
            transparent: self.shows_transparency_grid,
            output_size: self.output_size,
            captions: caption_rasters,
            gpu_wait: playing.then_some(GPU_WAIT_PLAYING),
            abandon_wait,
            ..RenderOptions::default()
        };
        let inputs =
            Inputs { grade, split: split.then_some((&ungraded as &_, columns)), mattes: None, source: &source };
        let frame = comp.render(requests, &canvas, &options, &inputs)?;
        super::frame_trace::note_gpu_wait(frame.gpu_wait_ms);
        super::frame_trace::note_compose_phases(frame.phase_ms, frame.cpu_ms);
        if playing {
            self.stats.add(Stage::GpuWait, frame.gpu_wait_ms, 1);
        }
        Ok((frame.output, frame.working, frame.milliseconds, at_shown_size || thinned))
    }

    /// Length of a clip of the top sequence on the timeline.
    fn clip_length(&self, clip: Id) -> Option<Time> {
        self.timeline.tracks.iter().flat_map(|t| t.clips()).find(|c| c.id == clip).map(|c| c.duration())
    }

    /// How far behind a layer is that has no picture of its file at all: every frame since Play started (0 when not playing).
    fn frames_without_picture(&self) -> i64 {
        if self.state.rate().is_paused() {
            return 0;
        }
        let here = self.position.frame_index(self.timeline.frame_duration());
        self.played_span.map_or(0, |(start, _)| (here - start).abs())
    }

    fn display(
        &mut self,
        output: Option<sq_gpu::frames::GpuTexture>,
        linear: Option<sq_gpu::frames::GpuTexture>,
        want: &Wanted,
    ) {
        let traced = super::frame_trace::enabled().then(Instant::now);
        let cut = self.shown.as_ref().is_some_and(|prev| is_cut(prev, want));
        self.shown = Some(want.clone());
        self.shown_lag = want
            .keys
            .iter()
            .map(|k| {
                if self.has_picture_at_least(k) {
                    0
                } else {
                    self.cache
                        .keys()
                        .filter(|c| c.media == k.media && c.proxy == k.proxy)
                        .map(|c| (c.index - k.index).abs())
                        .min()
                        .unwrap_or_else(|| self.frames_without_picture())
                }
            })
            .max()
            .unwrap_or(0);
        self.shown_exact = want.keys.iter().all(|k| self.has_picture_at_least(k));
        self.picture_present = output.is_some();
        self.picture_generation += 1;
        let frame = output.map(|t| {
            let size = (t.width(), t.height());
            Arc::new(GpuFrame {
                planes: vec![t],
                layout: PlaneLayout::Rgba8Straight,
                size,
                color: SQFrameColorSpace::Rec709,
                pts: self.position,
                keep: None,
            })
        });
        if crate::probe::enabled() {
            let probe = crate::probe::PlayProbe::shared();
            if probe.awaiting_frame() == Some(self.position) {
                let now = crate::probe::now();
                probe.note(crate::probe::Stage::FirstFrame, None, now);
                if self.shown_exact {
                    probe.note(crate::probe::Stage::Exact, None, now);
                }
            }
        }
        if let Some((at, _)) = self.play_logged.take() {
            sq_core_time::milestones::note(&format!(
                "play: first picture after Play published at {:.0} ms (frame {})",
                at.elapsed().as_secs_f64() * 1e3,
                self.position.frame_index(self.timeline.frame_duration())
            ));
        }
        self.shared.publish(Shown {
            generation: self.picture_generation,
            position: self.position,
            frame,
            linear,
            exact: self.shown_exact,
            slot_us: if self.state.rate().is_paused() { None } else { self.chosen_slot },
        });
        if let Some(f) = &self.deps.on_shown {
            f();
        }
        if !self.state.rate().is_paused() {
            let frame = self.position.frame_index(self.timeline.frame_duration());
            self.skipped_frames += skipped_in_run(self.last_shown_frame, frame, self.state.rate().is_forward());
            if Some(frame) != self.last_shown_frame {
                self.shown_frames += 1; // not again when the exact picture replaces a stand-in
            }
            self.last_shown_frame = Some(frame);
            self.late.shown(frame, self.shown_exact, self.shown_lag, cut);
            if let Some(s) = self.played_span.as_mut() {
                s.1 = frame;
            }
            if let Some(t) = traced {
                self.trace_frame(want, frame, t);
            }
        }
    }

    /// Books the frame just published in the per-frame trace (`SQ_BENCH_CSV`); `since` is when `display` started.
    fn trace_frame(&self, want: &Wanted, frame: i64, since: Instant) {
        let layers: Vec<_> = want
            .keys
            .iter()
            .map(|k| {
                let exact = self.has_picture_at_least(k);
                let lag = if exact {
                    0
                } else {
                    self.cache
                        .keys()
                        .filter(|c| c.media == k.media && c.proxy == k.proxy)
                        .map(|c| (c.index - k.index).abs())
                        .min()
                        .unwrap_or_else(|| self.frames_without_picture())
                };
                super::frame_trace::LayerIn { media: k.media, standin: !exact, lag }
            })
            .collect();
        let pts = self.position.value() as f64 / self.position.timescale().max(1) as f64;
        let quality = match self.quality {
            DecodeScale::Full => "full",
            DecodeScale::Half => "half",
            DecodeScale::Quarter => "quarter",
        };
        let host_us = self.deps.display.as_ref().map_or(0, |d| d.micros(Instant::now()));
        super::frame_trace::note_frame(frame, pts, &layers, since.elapsed().as_secs_f64() * 1e3, quality, host_us);
    }

    // MARK: Cache strip

    /// Timeline spans whose pictures are all decoded (the ruler's cache strip): the frames around the playhead the cache
    /// window covers; a gap or a clip with a missing picture ends a span. Generated layers need no picture.
    pub fn cached_spans(&self) -> Vec<TimeRange> {
        let fd = self.timeline.frame_duration();
        let here = self.position.frame_index(fd);
        let ids: HashSet<(Id, i64)> = self.cache.keys().map(|k| (k.media, k.index)).collect();
        let playing = !self.state.rate().is_paused();
        let first = (here - if playing { 240 } else { 450 }).max(0);
        let last = here + if playing { 120 } else { 450 };
        let mut spans = Vec::new();
        let mut open: Option<i64> = None;
        let mut f = first;
        while f <= last {
            let layers = self.visible_layers_at(fd * f);
            let ready = !layers.is_empty()
                && layers.iter().all(|l| {
                    l.generator.is_some() || self.peek_key(l).is_some_and(|k| ids.contains(&(k.media, k.index)))
                });
            if ready {
                open.get_or_insert(f);
            } else if let Some(a) = open.take() {
                spans.push(TimeRange::from_end(fd * a, fd * f));
            }
            f += 4;
        }
        if let Some(a) = open {
            spans.push(TimeRange::from_end(fd * a, fd * (last + 1)));
        }
        spans
    }
}

impl Status {
    pub fn is_playing(&self) -> bool {
        self.rate.is_some_and(|r| !r.is_paused())
    }
}

/// Frame positions that went by unseen between two shown frames of a normal run in the play direction; a jump against the
/// direction or no earlier frame counts nothing.
pub(super) fn skipped_in_run(last: Option<i64>, frame: i64, forward: bool) -> u64 {
    let Some(last) = last else { return 0 };
    let step = if forward { frame - last } else { last - frame };
    u64::try_from(step - 1).unwrap_or(0)
}

/// `SQ_PLAY_TRACE=1`: decode requests and jobs (lane, frame range, start and end) on stderr; off by default.
pub(super) fn play_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SQ_PLAY_TRACE").is_some())
}

/// A decode of the scrub whose picture is coarser than the paused one (the quarter-size scrub read): the paused frame decodes
/// again, so the scrub's own job may stop when the scrub ends. At the paused size the scrub's picture is the exact one.
pub(super) fn is_scrub_preview_job(scrubbing: bool, key_divisor: u32, paused_divisor: u32) -> bool {
    scrubbing && key_divisor > paused_divisor
}

/// Seconds since the first trace line.
pub(super) fn trace_clock() -> f64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}
