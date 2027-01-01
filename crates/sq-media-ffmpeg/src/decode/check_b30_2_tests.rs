//! check: b30-2. A GPU decoder (D3D11VA, VA-API) that fails in the middle of a stream reports the error with its class and
//! stays a hardware decoder: the shared policy (`sq_media::hw_fallback`) moves the failing GOP to software and the next GOP
//! decodes in hardware again. Before, the decoder reopened itself in software for the whole stream and the policy never saw
//! an error. Windows and Linux with a GPU decoder only; they skip with a message elsewhere.

use super::hardware::HARDWARE_PATH;
use super::{FFmpegDemuxer, FFmpegVideoDecoder, hw_error_class};
use crate::shim;
use sq_core_time::Id;
use sq_media::demuxing::Demuxing;
use sq_media::hw_fallback::{FallbackDecoder, HwErrorClass, Verdicts};
use sq_media::media_error::MediaError;
use sq_media::video_decoding::{DecodedFrame, VideoDecoding};
use std::future::Future;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

/// Frames per GOP of the test clip, and its length.
const GOP: usize = 15;
const FRAMES: usize = 60;

fn block_on<T>(fut: impl Future<Output = T>) -> T {
    let mut fut = std::pin::pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn ffmpeg() -> Command {
    if let Some(own) = std::env::var_os("SQ_TEST_FFMPEG") {
        let mut command = Command::new(own);
        command.env_remove("LD_LIBRARY_PATH");
        return command;
    }
    let bundled = std::env::var_os("SQ_FFMPEG").map(|r| PathBuf::from(r).join("bin").join("ffmpeg"));
    Command::new(bundled.filter(|p| p.exists() || p.with_extension("exe").exists()).unwrap_or_else(|| "ffmpeg".into()))
}

/// A 2560x1440 H.264 clip (big enough for the GPU decoder) of four closed GOPs of 15 frames, without B-frames.
fn clip(name: &str) -> Option<PathBuf> {
    if !shim::AVAILABLE || !HARDWARE_PATH {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("sq-media-ffmpeg-b30-2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(name);
    let ok = ffmpeg()
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=2560x1440:rate=30:duration=2"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "0", "-g", "15", "-keyint_min", "15"])
        .args(["-sc_threshold", "0"])
        .arg(&path)
        .output()
        .is_ok_and(|o| o.status.success());
    (ok && path.exists()).then_some(path)
}

/// The clip with its GPU decoder, or `None` (printed) when this machine has none for it.
fn hardware(name: &str) -> Option<(PathBuf, Arc<FFmpegDemuxer>, Arc<FFmpegVideoDecoder>)> {
    let path = clip(name)?;
    let demuxer = Arc::new(FFmpegDemuxer::open(&path).unwrap());
    let decoder = Arc::new(FFmpegVideoDecoder::new(Arc::clone(&demuxer), Id::from_u128(1), true, 4).unwrap());
    if !decoder.is_hardware() {
        sq_os::errln!("skipped {name}: the GPU decoder did not open ({})", decoder.decoder_name());
        return None;
    }
    assert_eq!(demuxer.index().count(), FRAMES);
    Some((path, demuxer, decoder))
}

fn class_of(result: &Result<Vec<DecodedFrame>, MediaError>) -> Option<HwErrorClass> {
    result.as_ref().err().and_then(hw_error_class)
}

/// The bare decoder: the error comes out with its class, and the decoder is the same hardware decoder afterwards.
#[test]
fn check_b30_2_a_hardware_decode_error_is_reported_and_the_decoder_stays_in_hardware() {
    let Some((_, _, hw)) = hardware("b30-2-error.mp4") else {
        sq_os::skip_test!("not checked: no FFmpeg GPU decoder for the clip here");
    };
    let name = hw.decoder_name();
    assert_eq!(block_on(hw.decode(0..=3)).unwrap().len(), 4);
    hw.fail_hardware_decode_at(Some(GOP + 5));
    let failed = block_on(hw.decode(GOP + 4..=GOP + 7));
    assert_eq!(
        class_of(&failed),
        Some(HwErrorClass::BadData),
        "the failed range must come back as an error with a class, not as {:?} frames of another decoder",
        failed.as_ref().map(Vec::len)
    );
    assert!(hw.is_hardware(), "one failed range must not move the whole stream to software");
    assert_eq!(hw.decoder_name(), name);
    hw.fail_hardware_decode_at(None);
    assert_eq!(block_on(hw.decode(2 * GOP..=2 * GOP + 3)).unwrap().len(), 4, "the next GOP decodes");
    assert!(hw.is_hardware());
    assert_eq!(hw.decoder_name(), name, "and it decodes in hardware");
}

/// Behind the policy, as the app opens it: every frame arrives, only the broken GOP has a software verdict.
#[test]
fn check_b30_2_one_broken_gop_goes_to_software_and_the_next_gop_is_hardware_again() {
    let Some((path, demuxer, hw)) = hardware("b30-2-policy.mp4") else {
        sq_os::skip_test!("not checked: no FFmpeg GPU decoder for the clip here");
    };
    let name = hw.decoder_name();
    hw.fail_hardware_decode_at(Some(GOP + 5));
    let verdicts = Arc::new(Verdicts::new());
    let software = move || {
        let demuxer = Arc::new(FFmpegDemuxer::open(&path)?);
        Ok(Arc::new(FFmpegVideoDecoder::new(demuxer, Id::from_u128(1), false, 0)?) as Arc<dyn VideoDecoding>)
    };
    let policy = FallbackDecoder::new(
        Arc::clone(&hw) as Arc<dyn VideoDecoding>,
        Arc::clone(&demuxer) as Arc<dyn Demuxing>,
        "b30-2".to_string(),
        hw_error_class,
        Box::new(software),
    )
    .with_verdicts(Arc::clone(&verdicts));
    let mut times = Vec::new();
    // Chunks of four, as playback asks.
    for from in (0..FRAMES).step_by(4) {
        let frames = block_on(policy.decode(from..=(from + 3).min(FRAMES - 1))).unwrap();
        times.extend(frames.iter().map(DecodedFrame::pts));
    }
    let wanted: Vec<_> = demuxer.index().entries().iter().map(|e| e.pts).collect();
    assert_eq!(times, wanted, "every frame once, in order");
    let index = demuxer.index();
    let software_gops: Vec<usize> = (0..FRAMES)
        .step_by(GOP)
        .filter(|&sync| verdicts.is_software("b30-2", index.sync_decode_ordinal(sync)))
        .collect();
    assert_eq!(software_gops, vec![GOP], "only the broken GOP moved to software");
    assert!(hw.is_hardware(), "the GOPs after the broken one are asked of the hardware decoder");
    assert_eq!(hw.decoder_name(), name, "which still is the GPU decoder");
}

/// Pictures that cannot be downloaded: the next decode reports a lost device once (the policy decodes that call's GOP in
/// software) and the decoder stays in hardware. A second run of failed downloads means this stream's pictures cannot be
/// read back here at all: that is reported as unsupported, which moves the whole file.
#[test]
fn check_b30_2_failed_downloads_cost_one_decode_call_and_not_the_whole_stream() {
    let Some((_, _, hw)) = hardware("b30-2-download.mp4") else {
        sq_os::skip_test!("not checked: no FFmpeg GPU decoder for the clip here");
    };
    let name = hw.decoder_name();
    assert_eq!(block_on(hw.decode(0..=3)).unwrap().len(), 4);
    for _ in 0..3 {
        hw.report_download(false);
    }
    assert!(hw.is_hardware(), "failed downloads must not move the whole stream to software");
    let first = block_on(hw.decode(4..=7));
    assert_eq!(class_of(&first), Some(HwErrorClass::DeviceLost), "the decode after the failed downloads reports them");
    assert_eq!(block_on(hw.decode(4..=7)).unwrap().len(), 4, "the call after it decodes");
    assert!(hw.is_hardware());
    assert_eq!(hw.decoder_name(), name, "in hardware");
    for _ in 0..3 {
        hw.report_download(false);
    }
    let second = block_on(hw.decode(8..=11));
    assert_eq!(class_of(&second), Some(HwErrorClass::Unsupported), "a second run of failed downloads moves the file");
}
