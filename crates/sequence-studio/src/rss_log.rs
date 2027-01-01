//! `SQ_RSS_LOG=<path>`: a sampler thread writes `t_s,rss_mb,gpu_mem_mb` once a second. The latest sample also feeds the
//! `rss_mb` column of `SQ_FRAME_CSV` (a per-frame read would fork `ps` on the Mac). `gpu_mem_mb` stays empty: wgpu has no cheap
//! per-process figure (shortcut: add it from the backend's allocator report when a GPU-memory curve is needed).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static LATEST_KB: AtomicU64 = AtomicU64::new(0);

/// Resident memory of this process in MB; `None` where the platform gives no figure.
/// Linux: `/proc/self/statm` (pages of 4 KiB); Windows: the working set; macOS: `ps` (unsafe code is forbidden, so no `task_info`).
#[cfg(target_os = "linux")]
pub(crate) fn read_mb() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: f64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096.0 / (1024.0 * 1024.0))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn read_mb() -> Option<f64> {
    crate::play_bench::rss_mb()
}

/// The newest sample, `None` before the first one or when sampling is off.
pub fn latest_mb() -> Option<f64> {
    match LATEST_KB.load(Ordering::Relaxed) {
        0 => None,
        kb => Some(kb as f64 / 1024.0),
    }
}

/// One CSV line of the sampler file.
pub(crate) fn line(t_s: f64, rss_mb: Option<f64>) -> String {
    format!("{t_s:.1},{},", rss_mb.map_or(String::new(), |v| format!("{v:.1}")))
}

/// Starts the sampler when `SQ_RSS_LOG` or `SQ_FRAME_CSV` is set; nothing otherwise.
pub fn start() {
    let path = std::env::var_os("SQ_RSS_LOG").filter(|p| !p.is_empty());
    if path.is_none() && !sq_core_time::frame_trace::enabled() {
        return;
    }
    let spawned = std::thread::Builder::new().name("sq-rss-sampler".into()).spawn(move || {
        use std::io::Write;
        let mut file = path.and_then(|p| std::fs::File::create(p).ok());
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "t_s,rss_mb,gpu_mem_mb");
        }
        let began = Instant::now();
        loop {
            let mb = read_mb();
            if let Some(mb) = mb {
                LATEST_KB.store((mb * 1024.0) as u64, Ordering::Relaxed);
            }
            if let Some(f) = file.as_mut() {
                let _ = writeln!(f, "{}", line(began.elapsed().as_secs_f64(), mb));
                let _ = f.flush();
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    drop(spawned);
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_sample_line_has_three_fields_and_an_empty_gpu_column() {
        assert_eq!(super::line(2.04, Some(512.46)), "2.0,512.5,");
        assert_eq!(super::line(3.0, None), "3.0,,");
    }

    #[test]
    fn the_process_memory_is_readable_here() {
        let mb = super::read_mb().expect("a figure on this platform");
        assert!(mb > 1.0 && mb < 1e6, "{mb}");
    }
}
