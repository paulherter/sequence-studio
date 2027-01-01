//! `SQ_FRAME_CSV=<path>`: one CSV row per displayed picture (columns in `sq_core_time::frame_trace::CSV_HEADER`), written by
//! a thread of its own. The stage columns are the work done since the previous row (decode on the lanes, upload and
//! compose on the render thread); `present_ms` and `ui_frame_ms` are the window loop's own. Costs nothing when unset.

use sq_core_time::Time;
use sq_core_time::frame_trace::{self, CsvWriter, FrameRow, PresentPairing};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static EXACT: AtomicBool = AtomicBool::new(true);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);

/// A composite was taken for display (`playback::pump`): whether every layer was exact and the engine's running counters.
pub fn shown(exact: bool, skipped: u64, late: u64) {
    EXACT.store(exact, Ordering::Relaxed);
    SKIPPED.store(skipped, Ordering::Relaxed);
    LATE.store(late, Ordering::Relaxed);
}

/// The writer and what the previous row saw.
pub struct FrameLog {
    writer: Option<CsvWriter>,
    began: Instant,
    generation: i64,
    skipped: u64,
    late: u64,
    pairing: PresentPairing,
    commented: bool,
    /// The newest present sequence number seen.
    latest_seq: u64,
}

impl FrameLog {
    /// Opens the file named by `SQ_FRAME_CSV`; inert when unset or not creatable.
    pub fn from_env() -> FrameLog {
        let writer = std::env::var_os("SQ_FRAME_CSV")
            .filter(|p| !p.is_empty())
            .and_then(|p| CsvWriter::create(std::path::Path::new(&p)));
        FrameLog {
            writer,
            began: Instant::now(),
            generation: -1,
            skipped: 0,
            late: 0,
            pairing: PresentPairing::new(cfg!(target_os = "macos")),
            commented: false,
            latest_seq: 0,
        }
    }

    /// Whether the window's drawables report glass times (decided once the layer exists); false: vsync estimate.
    pub fn set_glass(&mut self, on: bool) {
        if self.writer.is_some() && !self.commented {
            self.pairing = PresentPairing::new(on);
        }
    }

    /// Present `seq` reached the glass at `at`.
    pub fn glass(&mut self, seq: u64, at: Instant) {
        self.pairing.glass(seq, at.saturating_duration_since(self.began).as_secs_f64() * 1e3);
    }

    /// A present with sequence number `seq` happened: writes the rows whose glass time is known by now.
    pub fn presented(&mut self, seq: u64) {
        self.latest_seq = seq;
        let rows = self.pairing.ready(seq);
        self.write(rows);
    }

    fn write(&mut self, rows: Vec<FrameRow>) {
        let Some(writer) = &self.writer else { return };
        for r in rows {
            if !self.commented {
                self.commented = true;
                writer.comment(self.pairing.method());
            }
            writer.row(&r);
        }
    }

    /// A frame was presented as present `seq`; `shown` is the timeline frame of the picture on screen, `interval` one refresh.
    /// A row is written only when the picture is new (`generation` moved): the window redraws
    /// at the display rate, the clip does not.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        seq: u64,
        generation: i64,
        playhead: Time,
        frame_duration: Time,
        shown: Option<i64>,
        interval: Duration,
        present: Duration,
        ui_frame: Duration,
    ) {
        if self.writer.is_none() {
            return;
        }
        if generation == self.generation {
            return;
        }
        self.generation = generation;
        let (skipped, late) = (SKIPPED.load(Ordering::Relaxed), LATE.load(Ordering::Relaxed));
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let row = FrameRow {
            t_ms: ms(self.began.elapsed()),
            frame_index: playhead.frame_index(frame_duration),
            playhead_ticks: playhead.value(),
            stages: frame_trace::take(),
            present_ms: ms(present),
            ui_frame_ms: ms(ui_frame),
            late: late > self.late,
            standin: !EXACT.load(Ordering::Relaxed),
            dropped: skipped > self.skipped,
            rss_mb: crate::rss_log::latest_mb(),
            gpu_mem_mb: None,
            presented_ms: None,
            presented_interval_ms: None,
            source_frame: shown.unwrap_or_else(|| playhead.frame_index(frame_duration)),
            display_hz: if interval.is_zero() { 0.0 } else { 1.0 / interval.as_secs_f64() },
        };
        (self.skipped, self.late) = (skipped, late);
        self.pairing.push(seq, row, interval.as_secs_f64() * 1e3);
    }

    /// Writes what is queued and closes the file.
    pub fn finish(&mut self) {
        let rows = self.pairing.flush();
        self.write(rows);
        if let Some(w) = self.writer.take() {
            w.finish();
        }
    }
}

impl Drop for FrameLog {
    fn drop(&mut self) {
        self.finish();
    }
}
