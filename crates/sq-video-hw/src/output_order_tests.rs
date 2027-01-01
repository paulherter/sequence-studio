//! Mac-only: the order in which a VideoToolbox session hands out pictures. Apple's header only says the output callback
//! "will not necessarily be called in display order"; `Run::hold_head` and the status check of the decode loop rely on
//! decode order (asynchronous decompression without temporal processing). These tests pin that on streams with B-frame
//! reordering, so a system that changes it turns them red instead of holding a frame that still decodes (B29, B30).

#![cfg(target_os = "macos")]

use crate::codec::{Codec, PixelKind};
use crate::ffi::{Config, Session, Stamp};
use sq_core_time::Time;
use sq_media::demuxing::Demuxing;
use sq_media_ffmpeg::decode::{FFmpegDemuxer, flagged_full_range};
use sq_media_ffmpeg::shim;
use std::future::Future;
use std::path::PathBuf;
use std::process::Command;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

/// As many samples in flight as the decoder keeps (`decoder::WINDOW`).
const WINDOW: usize = 8;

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
    let bundled = std::env::var_os("SQ_FFMPEG").map(|r| PathBuf::from(r).join("bin").join("ffmpeg"));
    Command::new(bundled.filter(|p| p.exists()).unwrap_or_else(|| "ffmpeg".into()))
}

fn clip(name: &str, encode: &[&str]) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("sq-video-hw-order-tests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let ok = ffmpeg()
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=256x192:rate=30:duration=4"])
        .args(["-pix_fmt", "yuv420p"])
        .args(encode)
        .arg(&path)
        .output()
        .is_ok_and(|o| o.status.success());
    (ok && path.exists()).then_some(path)
}

fn stamp(t: Time) -> Stamp {
    Stamp { value: t.value(), timescale: i32::try_from(t.timescale()).unwrap() }
}

/// The tags (decode ordinals) of the pictures of the whole clip, in the order the session handed them out, and how many
/// samples went in.
fn output_order(path: &std::path::Path) -> (Vec<usize>, usize) {
    let demuxer = FFmpegDemuxer::open(path).unwrap();
    let info = demuxer.track_info();
    let format = demuxer.format_description().clone();
    let cfg = Config {
        codec: Codec::from_name(&format.codec).unwrap(),
        width: i32::try_from(info.width).unwrap(),
        height: i32::try_from(info.height).unwrap(),
        extradata: &format.extradata,
        pixel: PixelKind::for_stream(info.bit_depth, &info.chroma).unwrap(),
        full: flagged_full_range(demuxer.raw()),
    };
    let session = Session::new(&cfg).unwrap_or_else(|_| panic!("no hardware session for {}", path.display()));
    let count = demuxer.index().count();
    let samples = block_on(demuxer.samples_for(0..=count - 1)).unwrap();
    let first = usize::try_from(demuxer.index().sync_decode_ordinal(0)).unwrap();
    let (mut batch, mut order) = (Vec::new(), Vec::new());
    for (n, sample) in samples.iter().enumerate() {
        while session.inflight() >= WINDOW {
            session.wait_output(Duration::from_millis(10));
            session.take(&mut batch);
            order.extend(batch.drain(..).map(|out| out.tag));
        }
        session
            .submit(&sample.data, stamp(sample.pts), stamp(sample.dts), stamp(sample.duration), first + n)
            .unwrap_or_else(|_| panic!("sample {n} was refused"));
    }
    session.finish();
    session.take(&mut batch);
    order.extend(batch.drain(..).map(|out| out.tag));
    assert_eq!(session.failures().0, 0, "a closed-GOP clip decodes without a status");
    (order, samples.len())
}

/// True when the clip stores some frame before one that is shown earlier (B-frames).
fn is_reordered(path: &std::path::Path) -> bool {
    let demuxer = FFmpegDemuxer::open(path).unwrap();
    let entries = demuxer.index().entries();
    entries.windows(2).any(|pair| pair[0].decode_ordinal > pair[1].decode_ordinal)
}

/// check: b30-order. Pictures leave the session in decode order, also where decode and presentation order differ.
#[test]
fn check_b30_order_pictures_leave_the_session_in_decode_order() {
    if !shim::AVAILABLE || !ffmpeg().arg("-version").output().is_ok_and(|o| o.status.success()) {
        sq_os::skip_test!("not checked: the FFmpeg shim is not linked or no ffmpeg command is available");
    }
    let streams: [(&str, &[&str]); 3] = [
        ("order-x264.mp4", &["-c:v", "libx264", "-x264-params", "bframes=3:b-pyramid=normal:keyint=30"]),
        (
            "order-x265.mp4",
            &["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "bframes=4:b-pyramid=1:keyint=30:open-gop=0"],
        ),
        ("order-x264-open.mp4", &["-c:v", "libx264", "-x264-params", "bframes=2:keyint=30:open-gop=1"]),
    ];
    let mut checked = 0;
    for (name, encode) in streams {
        let Some(path) = clip(name, encode) else { continue };
        assert!(is_reordered(&path), "{name}: the clip must store frames out of presentation order");
        // Several rounds: an order that only holds most of the time is no order.
        for round in 0..5 {
            let (order, sent) = output_order(&path);
            assert_eq!(order.len(), sent, "{name} round {round}: every sample gave a picture");
            let late: Vec<_> =
                order.windows(2).filter(|pair| pair[0] >= pair[1]).map(|pair| (pair[0], pair[1])).collect();
            assert!(
                late.is_empty(),
                "{name} round {round}: pictures out of decode order (earlier, later tag): {late:?}"
            );
        }
        checked += 1;
    }
    if checked == 0 {
        sq_os::skip_test!("not checked: no encoder for a B-frame clip");
    }
}
