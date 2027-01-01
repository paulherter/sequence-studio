//! Per-frame stage timings for the real-window playback measurement (`SQ_FRAME_CSV`, see `docs/PLAYBACK-PERF.md`).
//! Off unless the variable is set: [`add`] is then one relaxed load. Stages run on different threads (decode on the lanes,
//! compose and upload on the render thread), so each is a sum of microseconds since the last [`take`]; the window loop
//! takes the sums once per displayed picture, so a row holds the work done since the previous row.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

/// The stages a row reports (present and UI frame are measured in the window loop itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStage {
    /// Demux and decode of a picture (`sq.decode`).
    Decode,
    /// CPU picture to GPU texture (`sq.upload`).
    Upload,
    /// The GPU composite of a frame (`sq.compose`).
    Compose,
}

/// Whether `SQ_FRAME_CSV` is set (read once).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SQ_FRAME_CSV").is_some_and(|v| !v.is_empty()))
}

static HW_FALLBACK_SEGMENTS: AtomicU64 = AtomicU64::new(0);

/// Counts one (file, GOP) segment that moved from the hardware decoder to software (`sq_media::hw_fallback`); returns the
/// new total. Always counted, whether the CSV is on or not.
pub fn note_hw_fallback_segment() -> u64 {
    HW_FALLBACK_SEGMENTS.fetch_add(1, Ordering::Relaxed) + 1
}

/// The `hw_fallback_segments` counter: segments decoded in software since the app started because the hardware failed.
pub fn hw_fallback_segments() -> u64 {
    HW_FALLBACK_SEGMENTS.load(Ordering::Relaxed)
}

static SUMS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Adds `ms` of `stage` work (no-op when tracing is off).
pub fn add(stage: TraceStage, ms: f64) {
    if enabled() {
        add_always(stage, ms);
    }
}

fn add_always(stage: TraceStage, ms: f64) {
    SUMS[stage as usize].fetch_add((ms.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
}

/// Milliseconds per stage since the last call, and clears them: `[decode, upload, compose]`.
pub fn take() -> [f64; 3] {
    let mut out = [0.0; 3];
    for (o, s) in out.iter_mut().zip(&SUMS) {
        *o = s.swap(0, Ordering::Relaxed) as f64 / 1000.0;
    }
    out
}

/// The column header of the frame CSV.
pub const CSV_HEADER: &str = "t_ms,frame_index,playhead_ticks,decode_ms,upload_ms,compose_ms,present_ms,ui_frame_ms,late,standin,dropped,rss_mb,gpu_mem_mb,presented_ms,presented_interval_ms,source_frame,display_hz";

/// One displayed frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameRow {
    pub t_ms: f64,
    pub frame_index: i64,
    pub playhead_ticks: i64,
    /// `[decode, upload, compose]` since the previous row.
    pub stages: [f64; 3],
    pub present_ms: f64,
    pub ui_frame_ms: f64,
    pub late: bool,
    pub standin: bool,
    pub dropped: bool,
    pub rss_mb: Option<f64>,
    pub gpu_mem_mb: Option<f64>,
    /// When the picture reached the glass, ms on the same clock as `t_ms` (see [`PresentPairing`] for the method).
    pub presented_ms: Option<f64>,
    /// `presented_ms` minus the previous row's.
    pub presented_interval_ms: Option<f64>,
    /// The timeline frame index of the picture shown (not the playhead, which leads it).
    pub source_frame: i64,
    /// The display's refresh rate, Hz (0 unknown).
    pub display_hz: f64,
}

impl FrameRow {
    /// The CSV line (no newline); an unknown RSS or GPU memory is an empty field.
    pub fn csv(&self) -> String {
        let opt = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.1}"));
        format!(
            "{:.3},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{},{},{},{},{},{:.2}",
            self.t_ms,
            self.frame_index,
            self.playhead_ticks,
            self.stages[0],
            self.stages[1],
            self.stages[2],
            self.present_ms,
            self.ui_frame_ms,
            u8::from(self.late),
            u8::from(self.standin),
            u8::from(self.dropped),
            opt(self.rss_mb),
            opt(self.gpu_mem_mb),
            self.presented_ms.map_or(String::new(), |v| format!("{v:.3}")),
            self.presented_interval_ms.map_or(String::new(), |v| format!("{v:.3}")),
            self.source_frame,
            self.display_hz,
        )
    }
}

/// Rows that wait for the glass time of their present. The display reports when a drawable reached the glass a few
/// presents after the present call, so a row is held until its sequence number has a glass time (Mac `presentedTime`,
/// method `glass`), or until [`PresentPairing::EXPIRE`] presents passed without one; then, and always on platforms with no
/// present timestamps (Linux, Windows: shortcut: no Wayland presentation-time or DXGI statistics yet, add them there),
/// the time is estimated: the row's own time rounded up to the next vsync of a grid anchored at the first row (`vsync-estimate`).
pub struct PresentPairing {
    pending: std::collections::VecDeque<(u64, FrameRow, f64)>,
    glass: std::collections::HashMap<u64, f64>,
    last: Option<f64>,
    anchor: Option<f64>,
    glass_on: bool,
}

impl PresentPairing {
    /// Presents to wait for a glass time before the row falls back to the estimate.
    pub const EXPIRE: u64 = 24;

    pub fn new(glass_on: bool) -> PresentPairing {
        PresentPairing { pending: Default::default(), glass: Default::default(), last: None, anchor: None, glass_on }
    }

    /// The comment line for the CSV: how `presented_ms` was obtained.
    pub fn method(&self) -> &'static str {
        if self.glass_on {
            "# presented_ms: glass (CAMetalLayer drawable presentedTime), vsync-estimate when missing"
        } else {
            "# presented_ms: vsync-estimate (row time rounded up to the next vsync; no platform present timestamps)"
        }
    }

    /// Present `seq` reached the glass at `ms` (the rows' clock).
    pub fn glass(&mut self, seq: u64, ms: f64) {
        if self.glass.len() > 4096 {
            self.glass.clear();
        }
        self.glass.insert(seq, ms);
    }

    /// A row for present `seq` (`row.t_ms` is when it was presented); `interval_ms` is one display refresh.
    pub fn push(&mut self, seq: u64, row: FrameRow, interval_ms: f64) {
        self.pending.push_back((seq, row, interval_ms));
    }

    /// The rows that are ready, in order; `latest` is the newest present sequence number.
    pub fn ready(&mut self, latest: u64) -> Vec<FrameRow> {
        let mut out = Vec::new();
        while let Some((seq, _, _)) = self.pending.front() {
            let at = self.glass.get(seq).copied();
            if at.is_none() && self.glass_on && latest < seq + Self::EXPIRE {
                break;
            }
            let Some((seq, mut row, interval)) = self.pending.pop_front() else {
                break;
            };
            let at = at.or_else(|| self.glass.get(&seq).copied()).unwrap_or_else(|| self.estimate(row.t_ms, interval));
            row.presented_ms = Some(at);
            row.presented_interval_ms = self.last.map(|l| at - l);
            self.last = Some(at);
            out.push(row);
        }
        out
    }

    /// Everything still pending, estimated (the end of the run).
    pub fn flush(&mut self) -> Vec<FrameRow> {
        self.ready(u64::MAX / 2)
    }

    fn estimate(&mut self, t_ms: f64, interval_ms: f64) -> f64 {
        if interval_ms <= 0.0 {
            return t_ms;
        }
        let anchor = *self.anchor.get_or_insert(t_ms);
        anchor + ((t_ms - anchor) / interval_ms).ceil().max(0.0) * interval_ms
    }
}

/// Sends rows to a writer thread that owns the file, so the window loop never waits on the disk.
pub struct CsvWriter(std::sync::mpsc::Sender<String>, std::thread::JoinHandle<()>);

impl CsvWriter {
    /// Creates `path` with the header and the writer thread; `None` when the file cannot be created.
    pub fn create(path: &std::path::Path) -> Option<CsvWriter> {
        use std::io::Write;
        let mut file = std::io::BufWriter::new(std::fs::File::create(path).ok()?);
        writeln!(file, "{CSV_HEADER}").ok()?;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let handle = std::thread::Builder::new()
            .name("sq-frame-csv".into())
            .spawn(move || {
                let mut since_flush = 0;
                while let Ok(line) = rx.recv() {
                    let _ = writeln!(file, "{line}");
                    since_flush += 1;
                    // Never look for the next row with `try_recv` here: it takes the row off the channel.
                    if since_flush >= 8 {
                        let _ = file.flush();
                        since_flush = 0;
                    }
                }
                let _ = file.flush();
            })
            .ok()?;
        Some(CsvWriter(tx, handle))
    }

    /// Writes what is queued and closes the file.
    pub fn finish(self) {
        drop(self.0);
        let _ = self.1.join();
    }

    /// Queues one raw line (a `#` comment).
    pub fn comment(&self, line: &str) {
        let _ = self.0.send(line.to_string());
    }

    /// Queues one row.
    pub fn row(&self, row: &FrameRow) {
        let _ = self.0.send(row.csv());
    }
}

/// A page switch the driver (`SQ_DRIVE`) asks the window root for: 0 none, 1 Edit, 2 Color.
static PAGE_REQUEST: AtomicU8 = AtomicU8::new(0);

/// Asks for the Edit (`false`) or Color (`true`) page; the root applies it on its next frame.
pub fn request_page(color: bool) {
    PAGE_REQUEST.store(if color { 2 } else { 1 }, Ordering::Relaxed);
}

/// The pending page request once: `Some(true)` = Color.
pub fn take_page_request() -> Option<bool> {
    match PAGE_REQUEST.swap(0, Ordering::Relaxed) {
        0 => None,
        n => Some(n == 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_one_csv_line_in_header_order() {
        let row = FrameRow {
            t_ms: 1234.5678,
            frame_index: 37,
            playhead_ticks: 1_233_333,
            stages: [4.25, 0.5, 2.0],
            present_ms: 1.0,
            ui_frame_ms: 6.5,
            late: true,
            standin: false,
            dropped: true,
            rss_mb: Some(812.34),
            gpu_mem_mb: None,
            presented_ms: Some(1240.0),
            presented_interval_ms: Some(8.333),
            source_frame: 36,
            display_hz: 120.0,
        };
        let line = row.csv();
        assert_eq!(line, "1234.568,37,1233333,4.250,0.500,2.000,1.000,6.500,1,0,1,812.3,,1240.000,8.333,36,120.00");
        assert_eq!(line.split(',').count(), CSV_HEADER.split(',').count());
    }

    fn row_at(t: f64) -> FrameRow {
        FrameRow { t_ms: t, ..FrameRow::default() }
    }

    #[test]
    fn rows_wait_for_their_glass_time_and_get_intervals() {
        let mut p = PresentPairing::new(true);
        p.push(0, row_at(1.0), 8.0);
        p.push(1, row_at(9.0), 8.0);
        assert!(p.ready(1).is_empty());
        p.glass(0, 20.0);
        p.glass(1, 36.5);
        let rows = p.ready(2);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].presented_ms, rows[0].presented_interval_ms), (Some(20.0), None));
        assert_eq!((rows[1].presented_ms, rows[1].presented_interval_ms), (Some(36.5), Some(16.5)));
    }

    #[test]
    fn a_row_without_glass_time_expires_to_the_estimate() {
        let mut p = PresentPairing::new(true);
        p.push(0, row_at(5.0), 8.0);
        assert!(p.ready(PresentPairing::EXPIRE - 1).is_empty());
        let rows = p.ready(PresentPairing::EXPIRE);
        assert_eq!(rows[0].presented_ms, Some(5.0));
    }

    #[test]
    fn without_glass_rows_snap_up_to_the_vsync_grid() {
        let mut p = PresentPairing::new(false);
        for (i, t) in [10.0, 17.0, 31.0].into_iter().enumerate() {
            p.push(i as u64, row_at(t), 8.0);
        }
        let rows = p.ready(3);
        let at: Vec<f64> = rows.iter().map(|r| r.presented_ms.unwrap()).collect();
        assert_eq!(at, vec![10.0, 18.0, 34.0]);
        assert_eq!(rows[2].presented_interval_ms, Some(16.0));
    }

    #[test]
    fn stage_sums_are_taken_once_and_cleared() {
        let _ = take();
        add_always(TraceStage::Decode, 1.5);
        add_always(TraceStage::Decode, 2.0);
        add_always(TraceStage::Compose, 0.25);
        assert_eq!(take(), [3.5, 0.0, 0.25]);
        assert_eq!(take(), [0.0; 3]);
    }

    #[test]
    fn a_page_request_is_taken_once() {
        request_page(true);
        assert_eq!(take_page_request(), Some(true));
        assert_eq!(take_page_request(), None);
    }

    /// Rows come in bursts (one row without a glass time holds the ones behind it back): every one reaches the file.
    #[test]
    fn a_burst_of_rows_is_written_completely() {
        let dir = std::env::temp_dir().join(format!("sq-frame-csv-burst-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp folder");
        let path = dir.join("frames.csv");
        let w = CsvWriter::create(&path).expect("writer");
        for n in 0..200 {
            w.row(&FrameRow { source_frame: n, ..FrameRow::default() });
        }
        w.finish();
        let text = std::fs::read_to_string(&path).expect("file");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(text.lines().count(), 201, "header and every row");
    }

    #[test]
    fn the_writer_puts_header_and_rows_in_the_file() {
        let dir = std::env::temp_dir().join(format!("sq-frame-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp folder");
        let path = dir.join("frames.csv");
        let w = CsvWriter::create(&path).expect("writer");
        w.row(&FrameRow::default());
        w.finish();
        let text = std::fs::read_to_string(&path).expect("file");
        assert!(text.starts_with(CSV_HEADER) && text.lines().count() == 2, "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
