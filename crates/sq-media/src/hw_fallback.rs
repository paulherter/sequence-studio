//! One policy for every hardware decoder (VideoToolbox, D3D11VA, VA-API) that fails on part of a stream: the backend names
//! the error class, and [`FallbackDecoder`] decodes the GOP that failed in software while every other GOP stays on the
//! hardware. The verdict is kept per (file, GOP) for the session ([`Verdicts`]), so a second play of the same range never
//! asks the hardware there again. The switch happens inside the decode call that hit the error, which the playback lanes
//! issue ahead of the playhead, so the software pictures are there before they are shown.

use crate::demuxing::{BoxFuture, Demuxing};
use crate::media_error::MediaError;
use crate::video_decoding::{DecodedFrame, FrameSink, StopCheck, VideoDecoding};
use sq_core_model::VideoTrackInfo;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::RangeInclusive;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

/// Why a hardware decode failed, as every backend reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwErrorClass {
    /// The hardware refuses these samples (VideoToolbox -12909 on pictures whose references the file lacks).
    BadData,
    /// The hardware cannot decode this stream at all: every GOP of the file goes to software.
    Unsupported,
    /// The session or device is gone; the backend reopens it. The GOP in work is decoded in software for this decode call
    /// only: no verdict is kept, so the next call asks the (reset) hardware again.
    DeviceLost,
}

/// Maps a backend's error to its class; `None` is no hardware failure (a truncated or unreadable file fails either way).
pub type Classify = fn(&MediaError) -> Option<HwErrorClass>;

/// Where the decoder is for the frames in work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Hw,
    /// The hardware failed on this GOP (presentation frames); software is not open yet.
    HwFailed {
        gop: RangeInclusive<usize>,
        class: HwErrorClass,
    },
    /// This GOP is decoded in software.
    Sw {
        gop: RangeInclusive<usize>,
    },
}

/// What moves a [`Route`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    HwError {
        gop: RangeInclusive<usize>,
        class: HwErrorClass,
    },
    /// The session already knows this GOP fails in hardware.
    Remembered {
        gop: RangeInclusive<usize>,
    },
    SwReady,
    SwUnavailable,
    /// The software frames of the GOP are out.
    SegmentDone,
}

impl Route {
    /// Every transition of the policy: Hw → HwFailed(gop) → Sw(gop) → Hw; a remembered GOP goes Hw → Sw(gop) directly.
    /// An event that does not fit the state leaves it as it is.
    #[must_use]
    pub fn on(self, event: Event) -> Route {
        match (self, event) {
            (Route::Hw, Event::HwError { gop, class }) => Route::HwFailed { gop, class },
            (Route::Hw, Event::Remembered { gop }) => Route::Sw { gop },
            (Route::HwFailed { gop, .. }, Event::SwReady) => Route::Sw { gop },
            (Route::HwFailed { .. }, Event::SwUnavailable) => Route::Hw,
            (Route::Sw { .. }, Event::SegmentDone) => Route::Hw,
            (state, _) => state,
        }
    }
}

#[derive(Default)]
struct FileVerdict {
    /// When the file got its first verdict (a counter): the oldest file leaves when the table is full.
    since: u64,
    whole: bool,
    /// Decode ordinal of the sync sample of every GOP that failed in hardware.
    gops: BTreeSet<i64>,
}

/// The session's memory of GOPs the hardware failed on, by file ([`file_key`]). At most [`Verdicts::MAX_FILES`] files: the
/// file that got its first verdict longest ago leaves first (it is asked in hardware again, which costs one failed decode).
#[derive(Default)]
pub struct Verdicts {
    files: Mutex<BTreeMap<String, FileVerdict>>,
}

/// The name of a file in the verdicts: path, size and modification time, so a file replaced under the same path starts
/// without the old file's verdicts. A file whose facts cannot be read is named by its path alone.
pub fn file_key(path: &std::path::Path) -> String {
    let facts = std::fs::metadata(path).ok().map(|m| {
        let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        (m.len(), modified.map_or(0, |d| d.as_nanos()))
    });
    match facts {
        Some((size, modified)) => format!("{}|{size}|{modified}", path.display()),
        None => path.display().to_string(),
    }
}

impl Verdicts {
    /// Files with a verdict kept at once.
    pub const MAX_FILES: usize = 256;

    pub fn new() -> Verdicts {
        Verdicts::default()
    }

    /// How many files have a verdict.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The one store of the running app.
    pub fn session() -> Arc<Verdicts> {
        static SESSION: LazyLock<Arc<Verdicts>> = LazyLock::new(|| Arc::new(Verdicts::new()));
        Arc::clone(&SESSION)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, FileVerdict>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True when the GOP whose sync sample has decode ordinal `gop` is decoded in software.
    pub fn is_software(&self, file: &str, gop: i64) -> bool {
        self.lock().get(file).is_some_and(|f| f.whole || f.gops.contains(&gop))
    }

    /// True when nothing of `file` is known to fail (the common case: one lookup per decode call).
    pub fn is_clean(&self, file: &str) -> bool {
        !self.lock().contains_key(file)
    }

    /// Remembers the verdict (`gop` `None`: the whole file); true when it is new.
    pub fn remember(&self, file: &str, gop: Option<i64>) -> bool {
        let mut files = self.lock();
        if !files.contains_key(file) {
            if files.len() >= Verdicts::MAX_FILES
                && let Some(oldest) = files.iter().min_by_key(|(_, f)| f.since).map(|(name, _)| name.clone())
            {
                files.remove(&oldest);
            }
            let since = files.values().map(|f| f.since).max().map_or(0, |newest| newest + 1);
            files.insert(file.to_string(), FileVerdict { since, ..FileVerdict::default() });
        }
        let entry = files.entry(file.to_string()).or_default();
        match gop {
            Some(g) => !entry.whole && entry.gops.insert(g),
            None => !std::mem::replace(&mut entry.whole, true),
        }
    }
}

/// How many (file, GOP) segments moved to software in this session (the `hw_fallback_segments` counter of the frame trace).
pub fn fallback_segments() -> u64 {
    sq_core_time::frame_trace::hw_fallback_segments()
}

/// Opens the software decoder of the same file.
pub type OpenSoftware = Box<dyn Fn() -> Result<Arc<dyn VideoDecoding>, MediaError> + Send + Sync>;

struct Inner {
    route: Route,
    software: Option<Arc<dyn VideoDecoding>>,
}

/// A hardware decoder with the software fallback policy around it.
pub struct FallbackDecoder {
    hardware: Arc<dyn VideoDecoding>,
    demuxer: Arc<dyn Demuxing>,
    file: String,
    open_software: OpenSoftware,
    classify: Classify,
    verdicts: Arc<Verdicts>,
    inner: Mutex<Inner>,
}

/// Frames on their way to the caller: each presentation time once, early through `deliver` or kept for the result.
struct Sink {
    deliver: Option<FrameSink>,
    seen: Mutex<HashSet<sq_core_time::Time>>,
    kept: Mutex<Vec<DecodedFrame>>,
}

impl Sink {
    fn first_time(&self, f: &DecodedFrame) -> bool {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert(f.pts())
    }

    fn early(&self, f: DecodedFrame) {
        if !self.first_time(&f) {
            return;
        }
        match &self.deliver {
            Some(deliver) => deliver(f),
            None => self.kept.lock().unwrap_or_else(PoisonError::into_inner).push(f),
        }
    }

    fn rest(&self, frames: Vec<DecodedFrame>) {
        for f in frames {
            if self.first_time(&f) {
                self.kept.lock().unwrap_or_else(PoisonError::into_inner).push(f);
            }
        }
    }

    fn has(&self, pts: sq_core_time::Time) -> bool {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).contains(&pts)
    }
}

impl FallbackDecoder {
    /// `file` names the stream in the session's verdicts (its path); `demuxer` is the hardware decoder's (its GOP table).
    pub fn new(
        hardware: Arc<dyn VideoDecoding>,
        demuxer: Arc<dyn Demuxing>,
        file: String,
        classify: Classify,
        open_software: OpenSoftware,
    ) -> FallbackDecoder {
        FallbackDecoder {
            hardware,
            demuxer,
            file,
            open_software,
            classify,
            verdicts: Verdicts::session(),
            inner: Mutex::new(Inner { route: Route::Hw, software: None }),
        }
    }

    /// A verdict store of its own (tests).
    #[must_use]
    pub fn with_verdicts(mut self, verdicts: Arc<Verdicts>) -> FallbackDecoder {
        self.verdicts = verdicts;
        self
    }

    /// Where the policy stands (tests; between decode calls it is `Hw`).
    pub fn route(&self) -> Route {
        self.lock().route.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn step(&self, event: Event) {
        let mut inner = self.lock();
        inner.route = std::mem::replace(&mut inner.route, Route::Hw).on(event);
    }

    fn software(&self) -> Result<Arc<dyn VideoDecoding>, MediaError> {
        if let Some(sw) = self.lock().software.as_ref() {
            return Ok(Arc::clone(sw));
        }
        // Opened outside the lock (it reads the file); a second opener's decoder is dropped.
        let opened = (self.open_software)()?;
        Ok(Arc::clone(self.lock().software.get_or_insert(opened)))
    }

    /// `lost`: GOPs of this call the device was lost on. A leading picture of an open GOP goes with the GOP before it too:
    /// the hardware can only build it by decoding that GOP again, which is the one it failed on.
    fn software_here(&self, index: usize, lost: &BTreeSet<i64>) -> bool {
        let table = self.demuxer.index();
        let software = |gop: i64| lost.contains(&gop) || self.verdicts.is_software(&self.file, gop);
        software(table.sync_decode_ordinal(index)) || software(table.reference_start_ordinal(index))
    }

    /// The hardware failed with `class` on the sample of frame `failed` (when the backend names it) and frame `missing` did
    /// not arrive: the GOP of the failed sample (or the file) moves to software. That sample may be pre-roll of an earlier
    /// GOP than the missing frame's; blaming the missing frame moved a good GOP to software (B30: the head GOP of a cut
    /// clip failed again as pre-roll of the second GOP's leading pictures). When the backend names no sample, or names a
    /// GOP that is in software already (blaming it again would change nothing), the missing frame's GOP moves. Returns the
    /// GOP when the move holds for the running call only (a lost device).
    fn fail(
        &self,
        missing: usize,
        failed: Option<usize>,
        lost: &BTreeSet<i64>,
        class: HwErrorClass,
        error: &MediaError,
    ) -> Option<i64> {
        let index = self.demuxer.index();
        let blamed = failed.filter(|&f| f < index.count() && !self.software_here(f, lost)).unwrap_or(missing);
        let gop = index.gop(blamed);
        let whole = class == HwErrorClass::Unsupported;
        let ordinal = index.sync_decode_ordinal(blamed);
        let lost = class == HwErrorClass::DeviceLost;
        if lost || self.verdicts.remember(&self.file, (!whole).then_some(ordinal)) {
            let total = sq_core_time::frame_trace::note_hw_fallback_segment();
            let scope = if whole { "the whole file".to_string() } else { format!("frames {gop:?}") };
            let at = failed.map_or_else(|| "an unknown frame".to_string(), |f| format!("frame {f}"));
            let line = format!(
                "decode: hardware decoder failed ({class:?}, {error}) at {at} with frame {missing} undelivered on {}; {scope} decoded in software (hw_fallback_segments {})",
                self.file, total
            );
            sq_os::errln!("{line}");
            sq_core_time::milestones::note(&line);
        }
        self.step(Event::HwError { gop, class });
        // The failed hardware decoder starts its next range with a seek.
        self.hardware.invalidate();
        lost.then_some(ordinal)
    }

    async fn run(
        &self,
        range: RangeInclusive<usize>,
        needed_from: Option<usize>,
        deliver: Option<FrameSink>,
        stop: Option<StopCheck>,
    ) -> Result<Vec<DecodedFrame>, MediaError> {
        let index = self.demuxer.index();
        let count = index.count();
        let last = (*range.end()).min(count.saturating_sub(1));
        if count == 0 || *range.start() > last {
            return Ok(Vec::new());
        }
        let stop: StopCheck = stop.unwrap_or_else(|| Arc::new(|| false));
        let sink = Arc::new(Sink { deliver, seen: Mutex::new(HashSet::new()), kept: Mutex::new(Vec::new()) });
        let early = |sink: &Arc<Sink>| -> FrameSink {
            let sink = Arc::clone(sink);
            Box::new(move |f| sink.early(f))
        };
        // A frame the caller must get: shown by the edit list and not skippable by the seek hint.
        let required = |i: usize| index.entries()[i].duration.value() != 0 && needed_from.is_none_or(|n| i >= n);
        let mut at = *range.start();
        // Every failure moves at least one GOP to software, so the loop ends; the bound is a guard against a backend that
        // keeps failing on a GOP it no longer gets.
        let mut failures = 0usize;
        let mut lost: BTreeSet<i64> = BTreeSet::new();
        while at <= last && !stop() {
            let clean = lost.is_empty() && self.verdicts.is_clean(&self.file);
            let software = !clean && self.software_here(at, &lost);
            let mut end = if clean { last } else { at };
            while end < last && self.software_here(end + 1, &lost) == software {
                end += 1;
            }
            if software {
                self.step(Event::Remembered { gop: index.gop(at) });
                let sw = match self.software() {
                    Ok(sw) => sw,
                    Err(e) => {
                        self.step(Event::SwUnavailable);
                        return Err(e);
                    }
                };
                self.step(Event::SwReady);
                let done = sw.decode_until(at..=end, needed_from, early(&sink), Arc::clone(&stop)).await;
                self.step(Event::SegmentDone);
                sink.rest(done?);
                at = end + 1;
                continue;
            }
            match self.hardware.decode_until(at..=end, needed_from, early(&sink), Arc::clone(&stop)).await {
                Ok(rest) => {
                    sink.rest(rest);
                    at = end + 1;
                }
                Err(e) => {
                    let Some(class) = (self.classify)(&e) else { return Err(e) };
                    failures += 1;
                    let missing = (at..=end).find(|&i| required(i) && !sink.has(index.entries()[i].pts));
                    match missing {
                        Some(_) if failures > count + 1 => return Err(e),
                        Some(i) => {
                            let moved = self.fail(i, self.hardware.failed_frame(), &lost, class, &e);
                            lost.extend(moved);
                            at = i;
                        }
                        // Everything of the range arrived before the error: nothing to redo.
                        None => at = end + 1,
                    }
                }
            }
        }
        let mut kept = std::mem::take(&mut *sink.kept.lock().unwrap_or_else(PoisonError::into_inner));
        kept.sort_by_key(DecodedFrame::pts);
        Ok(kept)
    }
}

impl VideoDecoding for FallbackDecoder {
    fn info(&self) -> &VideoTrackInfo {
        self.hardware.info()
    }

    fn is_hardware(&self) -> bool {
        self.hardware.is_hardware()
    }

    fn report_download(&self, ok: bool) {
        self.hardware.report_download(ok);
    }

    fn decode(&self, range: RangeInclusive<usize>) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        Box::pin(self.run(range, None, None, None))
    }

    fn decode_deliver(
        &self,
        range: RangeInclusive<usize>,
        deliver: FrameSink,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        Box::pin(self.run(range, None, Some(deliver), None))
    }

    fn decode_needed_from(
        &self,
        range: RangeInclusive<usize>,
        needed_from: Option<usize>,
        deliver: FrameSink,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        Box::pin(self.run(range, needed_from, Some(deliver), None))
    }

    fn decode_until(
        &self,
        range: RangeInclusive<usize>,
        needed_from: Option<usize>,
        deliver: FrameSink,
        stop: StopCheck,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        Box::pin(self.run(range, needed_from, Some(deliver), Some(stop)))
    }

    fn invalidate(&self) {
        self.hardware.invalidate();
        if let Some(sw) = self.lock().software.as_ref() {
            sw.invalidate();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::demuxing::{DemuxedFormat, DemuxedSample};
    use crate::sample_index::{Entry, SampleIndex};
    use sq_core_time::{Id, Time};
    use sq_frame::sqframe::{SQFrame, SQFrameColorSpace, SQFramePixelFormat, SQFrameStorage};
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    struct NoStorage;
    impl SQFrameStorage for NoStorage {}

    const GOP: usize = 10;
    const FRAMES: usize = 40;

    fn block_on<T>(fut: impl Future<Output = T>) -> T {
        let mut fut = std::pin::pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    /// 40 frames, a sync sample every 10, no reordering.
    struct Table {
        index: SampleIndex,
        format: DemuxedFormat,
    }

    fn table() -> Arc<Table> {
        let entries = (0..FRAMES)
            .map(|i| Entry {
                pts: Time::new(i as i64, 30),
                dts: Time::new(i as i64, 30),
                duration: Time::new(1, 30),
                is_sync: i % GOP == 0,
                decode_ordinal: i as i64,
            })
            .collect();
        Arc::new(Table { index: SampleIndex::new(entries), format: DemuxedFormat::new("h264", 16, 16, Vec::new()) })
    }

    impl Demuxing for Table {
        fn index(&self) -> &SampleIndex {
            &self.index
        }

        fn format_description(&self) -> &DemuxedFormat {
            &self.format
        }

        fn samples_for(&self, _range: RangeInclusive<usize>) -> BoxFuture<'_, Result<Vec<DemuxedSample>, MediaError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A decoder that marks its frames with `width` (1: hardware, 2: software), fails with `error` on every frame in `bad`
    /// (after delivering the frames before it) and counts the frames it was asked for.
    struct Fake {
        mark: usize,
        bad: Vec<usize>,
        error: MediaError,
        asked: Mutex<Vec<RangeInclusive<usize>>>,
    }

    fn fake(mark: usize, bad: &[usize], error: MediaError) -> Arc<Fake> {
        Arc::new(Fake { mark, bad: bad.to_vec(), error, asked: Mutex::default() })
    }

    impl VideoDecoding for Fake {
        fn info(&self) -> &VideoTrackInfo {
            unreachable!("the policy tests never ask for the track info")
        }

        fn is_hardware(&self) -> bool {
            self.mark == 1
        }

        fn decode(&self, range: RangeInclusive<usize>) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
            self.decode_deliver(range, Box::new(|_| {}))
        }

        fn decode_deliver(
            &self,
            range: RangeInclusive<usize>,
            deliver: FrameSink,
        ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
            self.asked.lock().unwrap().push(range.clone());
            Box::pin(async move {
                for i in range {
                    if self.bad.contains(&i) {
                        return Err(self.error.clone());
                    }
                    let frame = SQFrame::new(
                        self.mark,
                        1,
                        SQFramePixelFormat::Nv12,
                        SQFrameColorSpace::Unspecified,
                        Time::new(i as i64, 30),
                        Arc::new(NoStorage),
                    );
                    deliver(DecodedFrame::new(Id::from_u128(1), Time::new(1, 30), frame));
                }
                Ok(Vec::new())
            })
        }

        fn invalidate(&self) {}
    }

    /// 40 frames, a sync sample at 0, 10, 20 and 30, open GOPs: the two frames before each later sync sample are its
    /// leading pictures (they decode after it and reference the GOP before).
    fn open_table() -> Arc<Table> {
        let mut order: Vec<usize> = Vec::new();
        for gop in 0..FRAMES / GOP {
            let sync = gop * GOP;
            order.push(sync);
            if gop > 0 {
                order.extend([sync - 2, sync - 1]);
            }
            let end = if gop + 1 < FRAMES / GOP { sync + GOP - 2 } else { sync + GOP };
            order.extend(sync + 1..end);
        }
        let entries = (0..FRAMES)
            .map(|i| {
                let ordinal = order.iter().position(|&p| p == i).unwrap() as i64;
                Entry {
                    pts: Time::new(i as i64, 30),
                    dts: Time::new(ordinal, 30),
                    duration: Time::new(1, 30),
                    is_sync: i % GOP == 0,
                    decode_ordinal: ordinal,
                }
            })
            .collect();
        Arc::new(Table { index: SampleIndex::new(entries), format: DemuxedFormat::new("hevc", 16, 16, Vec::new()) })
    }

    /// A hardware decoder as the real ones are on an open-GOP file: a range is decoded from the sync sample its first frame
    /// needs (one GOP earlier for a leading picture). It fails when a `bad` frame lies on that way and names it; `named`
    /// overrides the frame it names.
    struct Prerolling {
        table: Arc<Table>,
        bad: Vec<usize>,
        named: Option<usize>,
        asked: Mutex<Vec<RangeInclusive<usize>>>,
        failed: Mutex<Option<usize>>,
    }

    fn prerolling(table: &Arc<Table>, bad: &[usize], named: Option<usize>) -> Arc<Prerolling> {
        Arc::new(Prerolling {
            table: Arc::clone(table),
            bad: bad.to_vec(),
            named,
            asked: Mutex::default(),
            failed: Mutex::default(),
        })
    }

    impl VideoDecoding for Prerolling {
        fn info(&self) -> &VideoTrackInfo {
            unreachable!("the policy tests never ask for the track info")
        }

        fn is_hardware(&self) -> bool {
            true
        }

        fn failed_frame(&self) -> Option<usize> {
            *self.failed.lock().unwrap()
        }

        fn decode(&self, range: RangeInclusive<usize>) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
            self.decode_deliver(range, Box::new(|_| {}))
        }

        fn decode_deliver(
            &self,
            range: RangeInclusive<usize>,
            deliver: FrameSink,
        ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
            self.asked.lock().unwrap().push(range.clone());
            Box::pin(async move {
                let start = self.table.index.decode_start_index(*range.start());
                if let Some(bad) = (start..=*range.end()).find(|i| self.bad.contains(i)) {
                    *self.failed.lock().unwrap() = Some(self.named.unwrap_or(bad));
                    return Err(MediaError::DecodeFailed(-12909));
                }
                for i in range {
                    let frame = SQFrame::new(
                        1,
                        1,
                        SQFramePixelFormat::Nv12,
                        SQFrameColorSpace::Unspecified,
                        Time::new(i as i64, 30),
                        Arc::new(NoStorage),
                    );
                    deliver(DecodedFrame::new(Id::from_u128(1), Time::new(1, 30), frame));
                }
                Ok(Vec::new())
            })
        }

        fn invalidate(&self) {}
    }

    fn wrapped_on(
        table: &Arc<Table>,
        hw: &Arc<Prerolling>,
        sw: &Arc<Fake>,
        verdicts: &Arc<Verdicts>,
    ) -> FallbackDecoder {
        let sw = Arc::clone(sw);
        FallbackDecoder::new(
            Arc::clone(hw) as Arc<dyn VideoDecoding>,
            Arc::clone(table) as Arc<dyn Demuxing>,
            "clip.mp4".to_string(),
            classify,
            Box::new(move || Ok(Arc::clone(&sw) as Arc<dyn VideoDecoding>)),
        )
        .with_verdicts(Arc::clone(verdicts))
    }

    #[test]
    fn a_failure_in_the_pre_roll_moves_its_own_gop_and_not_the_gop_of_the_missing_frame() {
        // The head GOP fails (frame 1). Frames 8 and 9 are leading pictures of the GOP at 10: the hardware builds them only
        // through the head GOP, fails there again, and the missing frame (8) belongs to the second GOP.
        let table = open_table();
        let (hw, sw) = (prerolling(&table, &[1], None), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let d = wrapped_on(&table, &hw, &sw, &verdicts);
        let got = marks(&d, 5..=39);
        let wanted: Vec<usize> = (5..=39).map(|i| if i < 10 { 2 } else { 1 }).collect();
        assert_eq!(
            got, wanted,
            "the head GOP and the leading pictures that need it from software, the rest from hardware"
        );
        assert!(verdicts.is_software("clip.mp4", 0), "the head GOP has the verdict");
        for sync in [10, 20, 30] {
            let gop = table.index.sync_decode_ordinal(sync);
            assert!(!verdicts.is_software("clip.mp4", gop), "the GOP at {sync} stays in hardware");
        }
        assert_eq!(
            *hw.asked.lock().unwrap(),
            vec![5..=39, 10..=39],
            "the hardware is not asked for the leading pictures"
        );
        assert_eq!(*sw.asked.lock().unwrap(), vec![5..=9]);
        // A range that starts at a leading picture, on a new decoder of the same session.
        let again = wrapped_on(&table, &hw, &sw, &verdicts);
        assert_eq!(marks(&again, 8..=12), vec![2, 2, 1, 1, 1]);
    }

    #[test]
    fn a_failure_ahead_of_the_missing_frame_moves_the_gop_it_happened_in() {
        // The hardware reads ahead: it fails on frame 23 before frame 12 is out. GOP 20 moves, GOP 10 is asked again.
        let table = table();
        let (hw, sw) = (prerolling(&table, &[23], None), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let d = wrapped_on(&table, &hw, &sw, &verdicts);
        let got = marks(&d, 12..=39);
        let wanted: Vec<usize> = (12..=39).map(|i| if (20..30).contains(&i) { 2 } else { 1 }).collect();
        assert_eq!(got, wanted);
        assert!(verdicts.is_software("clip.mp4", 20) && !verdicts.is_software("clip.mp4", 10));
    }

    #[test]
    fn a_failure_named_in_a_gop_that_is_in_software_already_moves_the_gop_of_the_missing_frame() {
        // A backend that keeps naming frame 1 while it fails on 13: the second failure names a GOP that changes nothing, so
        // the missing frame's GOP moves and the call ends.
        let table = table();
        let (hw, sw) = (prerolling(&table, &[13], Some(1)), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let d = wrapped_on(&table, &hw, &sw, &verdicts);
        let got = marks(&d, 10..=39);
        let wanted: Vec<usize> = (10..=39).map(|i| if i < 20 { 2 } else { 1 }).collect();
        assert_eq!(got, wanted);
        assert!(verdicts.is_software("clip.mp4", 10));
    }

    fn classify(e: &MediaError) -> Option<HwErrorClass> {
        match e {
            MediaError::DecodeFailed(-12909) => Some(HwErrorClass::BadData),
            MediaError::DecodeFailed(_) => Some(HwErrorClass::DeviceLost),
            MediaError::UnsupportedCodec(_) => Some(HwErrorClass::Unsupported),
            _ => None,
        }
    }

    fn wrapped(hw: &Arc<Fake>, sw: &Arc<Fake>, verdicts: &Arc<Verdicts>) -> FallbackDecoder {
        let sw = Arc::clone(sw);
        FallbackDecoder::new(
            Arc::clone(hw) as Arc<dyn VideoDecoding>,
            table(),
            "clip.mp4".to_string(),
            classify,
            Box::new(move || Ok(Arc::clone(&sw) as Arc<dyn VideoDecoding>)),
        )
        .with_verdicts(Arc::clone(verdicts))
    }

    /// The decoder mark of every frame of `range`, in order.
    fn marks(d: &FallbackDecoder, range: RangeInclusive<usize>) -> Vec<usize> {
        let frames = block_on(d.decode(range.clone())).unwrap();
        let times: Vec<Time> = frames.iter().map(DecodedFrame::pts).collect();
        assert_eq!(times, range.map(|i| Time::new(i as i64, 30)).collect::<Vec<_>>(), "every frame once, in order");
        frames.iter().map(|f| f.frame.width).collect()
    }

    #[test]
    fn every_transition_of_the_route() {
        let gop = 10..=19;
        let failed = Route::Hw.on(Event::HwError { gop: gop.clone(), class: HwErrorClass::BadData });
        assert_eq!(failed, Route::HwFailed { gop: gop.clone(), class: HwErrorClass::BadData });
        assert_eq!(failed.clone().on(Event::SwUnavailable), Route::Hw);
        let sw = failed.on(Event::SwReady);
        assert_eq!(sw, Route::Sw { gop: gop.clone() });
        assert_eq!(sw.clone().on(Event::SwReady), sw, "an event that does not fit changes nothing");
        assert_eq!(sw.on(Event::SegmentDone), Route::Hw);
        assert_eq!(Route::Hw.on(Event::Remembered { gop: gop.clone() }), Route::Sw { gop });
        assert_eq!(Route::Hw.on(Event::SegmentDone), Route::Hw);
    }

    #[test]
    fn only_the_gop_the_hardware_failed_on_is_decoded_in_software() {
        let (hw, sw) = (fake(1, &[13], MediaError::DecodeFailed(-12909)), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let d = wrapped(&hw, &sw, &verdicts);
        let got = marks(&d, 5..=34);
        // Frames 10..=12 left the hardware before it failed on 13: they are good pictures and are not decoded twice.
        let wanted: Vec<usize> = (5..=34).map(|i| if (13..20).contains(&i) { 2 } else { 1 }).collect();
        assert_eq!(got, wanted, "the rest of the failed GOP from software, every other frame from hardware");
        assert_eq!(d.route(), Route::Hw);
        assert_eq!(*sw.asked.lock().unwrap(), vec![13..=19], "software decodes what was missing of the GOP");
    }

    #[test]
    fn a_second_play_never_asks_the_hardware_for_the_failed_gop() {
        let (hw, sw) = (fake(1, &[13], MediaError::DecodeFailed(-12909)), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let before = fallback_segments();
        marks(&wrapped(&hw, &sw, &verdicts), 0..=39);
        hw.asked.lock().unwrap().clear();
        // A new decoder of the same file (the second play opens its own lane) in the same session.
        let again = wrapped(&hw, &sw, &verdicts);
        let got = marks(&again, 0..=39);
        assert!(got[10..20].iter().all(|&m| m == 2) && got[..10].iter().all(|&m| m == 1));
        assert_eq!(*hw.asked.lock().unwrap(), vec![0..=9, 20..=39], "hardware is asked only for the good GOPs");
        assert!(fallback_segments() > before, "the segment was counted");
        assert!(!verdicts.remember("clip.mp4", Some(10)), "one verdict per (file, GOP)");
    }

    #[test]
    fn an_unsupported_stream_moves_the_whole_file_and_another_file_stays_in_hardware() {
        let (hw, sw) =
            (fake(1, &[0], MediaError::UnsupportedCodec("x".to_string())), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        assert!(marks(&wrapped(&hw, &sw, &verdicts), 0..=39).iter().all(|&m| m == 2));
        assert!(verdicts.is_software("clip.mp4", 30) && !verdicts.is_software("other.mp4", 30));
    }

    #[test]
    fn a_lost_device_moves_the_gop_for_one_call_and_the_next_call_asks_the_hardware_again() {
        let (hw, sw) = (fake(1, &[13], MediaError::DecodeFailed(-1)), fake(2, &[], MediaError::Truncated));
        let verdicts = Arc::new(Verdicts::new());
        let d = wrapped(&hw, &sw, &verdicts);
        let got = marks(&d, 0..=39);
        assert!(
            got[13..20].iter().all(|&m| m == 2) && got[20..].iter().all(|&m| m == 1),
            "this call: software, then hardware"
        );
        assert!(verdicts.is_clean("clip.mp4"), "a lost device leaves no verdict");
        hw.asked.lock().unwrap().clear();
        marks(&d, 10..=19);
        assert_eq!(hw.asked.lock().unwrap().first(), Some(&(10..=19)), "the next call starts in hardware");
    }

    #[test]
    fn the_verdict_table_never_holds_more_than_its_limit_and_drops_the_oldest_file() {
        let verdicts = Verdicts::new();
        for n in 0..Verdicts::MAX_FILES * 3 {
            assert!(verdicts.remember(&format!("clip-{n}.mp4"), Some(0)));
            assert!(verdicts.len() <= Verdicts::MAX_FILES);
        }
        assert_eq!(verdicts.len(), Verdicts::MAX_FILES);
        assert!(!verdicts.is_software("clip-0.mp4", 0), "the oldest file left");
        assert!(verdicts.is_software(&format!("clip-{}.mp4", Verdicts::MAX_FILES * 3 - 1), 0), "the newest stays");
    }

    #[test]
    fn a_replaced_file_has_another_key() {
        let dir = std::env::temp_dir().join(format!("sq-hw-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.mp4");
        std::fs::write(&path, b"one").unwrap();
        let first = file_key(&path);
        std::fs::write(&path, b"another file").unwrap();
        assert_ne!(first, file_key(&path), "size (and time) are part of the key");
        assert_eq!(file_key(&dir.join("missing.mp4")), dir.join("missing.mp4").display().to_string());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn an_error_without_a_class_and_a_software_failure_stay_errors() {
        let verdicts = Arc::new(Verdicts::new());
        let (hw, sw) = (fake(1, &[13], MediaError::Truncated), fake(2, &[], MediaError::Truncated));
        assert_eq!(block_on(wrapped(&hw, &sw, &verdicts).decode(0..=39)).err(), Some(MediaError::Truncated));
        assert!(verdicts.is_clean("clip.mp4"));
        let (hw, sw) = (fake(1, &[13], MediaError::DecodeFailed(-1)), fake(2, &[15], MediaError::Unreadable));
        let d = wrapped(&hw, &sw, &verdicts);
        assert_eq!(block_on(d.decode(0..=39)).err(), Some(MediaError::Unreadable));
        assert_eq!(d.route(), Route::Hw);
    }
}
