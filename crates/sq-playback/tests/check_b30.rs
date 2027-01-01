//! check: B30. VideoToolbox answers `kVTVideoDecoderBadDataErr` (-12909) for some pictures at the head of a clip that another
//! tool cut at an open GOP. The fixed cases are the three cuts of the seeded `random_cut_points` guard in sq-video-hw that
//! failed on macOS 27.2.1. Through the app's opener every frame of the failing range and of the head zone must arrive, at
//! Full quality, at its own time, and equal the software decode of the same frame (what the export reads).

#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sq_core_time::Id;
use sq_frame::sqframe::DecodeQuality;
use sq_gpu::frames::GpuFrame;
use sq_gpu::gpu::Gpu;
use sq_media::media_opener::{MediaOpener, OpenedMedia};
use sq_media::video_decoding::{DecodedFrame, HEAD_HOLD_FRAMES};
use sq_playback::engine::media_source::{DefaultOpener, block_on, picture_of};
use sq_playback::engine::stats::PlayStats;
use sq_render::program::CpuPlanes;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// `-ss`, `-t`, first and last frame of the range that failed.
const CASES: [(f64, f64, usize, usize); 3] = [(7.936, 1.986, 23, 33), (12.979, 4.464, 6, 91), (12.999, 3.497, 21, 98)];

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sq-check-b30-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn ffmpeg(args: &[&str], out: &Path) -> bool {
    Command::new("ffmpeg").args(["-y", "-v", "error"]).args(args).arg(out).output().is_ok_and(|o| o.status.success())
        && out.exists()
}

/// The packed planes of one decoded frame: read back from the GPU (hardware) or downloaded (software).
fn bytes_of(gpu: &Arc<Gpu>, frame: DecodedFrame, stats: &PlayStats) -> Vec<u8> {
    if let Some(g) = frame.frame.storage_as::<GpuFrame>() {
        return g.planes.iter().flat_map(|p| gpu.read_texture(p).unwrap()).collect();
    }
    let picture = picture_of(frame, 1, false, stats).unwrap();
    picture.frame.storage_as::<CpuPlanes>().expect("downloaded planes").bytes.to_vec()
}

/// Decodes `range` on a decoder opened for it alone, as a seek or an export start does.
fn decode(opened: &OpenedMedia, range: RangeInclusive<usize>) -> Result<Vec<DecodedFrame>, String> {
    block_on(opened.decoder.decode(range)).map_err(|e| e.to_string())
}

#[test]
fn check_b30_head_frames_videotoolbox_refuses_arrive_in_full_quality_and_equal_the_software_decode() {
    let Ok(gpu) = Gpu::new() else {
        sq_os::skip_test!("not checked: no GPU adapter");
    };
    let full = scratch("opengop-full-x264.mp4");
    let source = ["-f", "lavfi", "-i", "testsrc2=size=256x192:rate=30000/1001:duration=20", "-pix_fmt", "yuv420p"];
    let codec = ["-c:v", "libx264", "-x264-params", "bframes=2:keyint=30:open-gop=1"];
    if !ffmpeg(&[&source[..], &codec[..]].concat(), &full) {
        sq_os::skip_test!("not checked: no ffmpeg command with libx264 for the open-GOP source");
    }
    let stats = PlayStats::new();
    let hardware = DefaultOpener::new(Some(Arc::clone(&gpu)));
    let software = DefaultOpener::new(None).with_software_ffmpeg(true);
    let mut failures = Vec::new();
    for (n, (start, length, first, last)) in CASES.into_iter().enumerate() {
        let clip = scratch(&format!("b30-{n}.mp4"));
        let (ss, t) = (format!("{start:.3}"), format!("{length:.3}"));
        assert!(ffmpeg(&["-ss", &ss, "-t", &t, "-i", full.to_str().unwrap(), "-c", "copy"], &clip), "cut {n}");
        let label = format!("-ss {start} -t {length}");
        let reference_source = software.open(&clip, Id::from_u128(1)).unwrap();
        let count = reference_source.demuxer.index().count();
        let reference: Vec<Vec<u8>> =
            decode(&reference_source, 0..=count - 1).unwrap().into_iter().map(|f| bytes_of(&gpu, f, &stats)).collect();
        assert_eq!(reference.len(), count, "{label}: the software decode gives every frame");
        for range in [first..=last, 0..=HEAD_HOLD_FRAMES.min(count - 1)] {
            let opened = hardware.open(&clip, Id::from_u128(2)).unwrap();
            assert!(opened.label.contains("videotoolbox"), "{label}: opened as {}", opened.label);
            let entries = opened.demuxer.index().entries();
            let frames = match decode(&opened, range.clone()) {
                Ok(frames) => frames,
                Err(e) => {
                    failures.push(format!("{label} {range:?} of {count}: {e}"));
                    continue;
                }
            };
            if frames.len() != range.clone().count() {
                failures.push(format!("{label} {range:?} of {count}: {} frames", frames.len()));
                continue;
            }
            for (i, frame) in range.clone().zip(frames) {
                if frame.pts() != entries[i].pts {
                    failures.push(format!("{label} {range:?}: frame {i} sits at another time"));
                } else if frame.frame.quality() != DecodeQuality::Full {
                    failures.push(format!("{label} {range:?}: frame {i} is not Full quality"));
                } else if bytes_of(&gpu, frame, &stats) != reference[i] {
                    failures.push(format!("{label} {range:?}: frame {i} differs from the software decode"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
