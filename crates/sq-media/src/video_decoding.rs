//! Port of `SQMedia/Sources/SQMedia/VideoDecoding.swift` (the variant without CoreVideo, which the Windows build uses).

use crate::demuxing::BoxFuture;
use crate::media_error::MediaError;
use sq_core_model::VideoTrackInfo;
use sq_core_time::{Id, Time};
use sq_frame::sqframe::{SQFrame, SQFramePixelFormat};
use std::ops::RangeInclusive;

/// One decoded frame: the neutral `SQFrame` (its presentation time is `pts`) plus the media and display duration.
#[derive(Clone)]
pub struct DecodedFrame {
    pub media: Id,
    pub duration: Time,
    pub frame: SQFrame,
}

impl DecodedFrame {
    pub fn new(media: Id, duration: Time, frame: SQFrame) -> DecodedFrame {
        DecodedFrame { media, duration, frame }
    }

    pub fn pts(&self) -> Time {
        self.frame.presentation_time
    }

    /// This picture shown at another frame slot (`pts`, `duration`): the pixels are shared, not copied.
    pub fn held_at(&self, pts: Time, duration: Time) -> DecodedFrame {
        let mut held = self.clone();
        held.frame.presentation_time = pts;
        held.duration = duration;
        held
    }

    /// Bytes the frame holds, from its size and pixel format (GPU textures included: they count against the same budget).
    pub fn byte_cost(&self) -> usize {
        let px = self.frame.width * self.frame.height;
        match self.frame.pixel_format {
            SQFramePixelFormat::Nv12 | SQFramePixelFormat::Nv12FullRange => px * 3 / 2,
            SQFramePixelFormat::P010 | SQFramePixelFormat::P010FullRange => px * 3,
            SQFramePixelFormat::P210 | SQFramePixelFormat::P210FullRange => px * 4,
            SQFramePixelFormat::Bgra8 | SQFramePixelFormat::Rgba8 => px * 4,
            SQFramePixelFormat::Rgba16f | SQFramePixelFormat::Ayuv16 => px * 8,
            SQFramePixelFormat::Rgba32f => px * 16,
            SQFramePixelFormat::Other(_) => px * 4,
        }
    }
}

/// How many frames before the end of a file a decoder may hold the last good picture for pictures it cannot produce.
pub const TAIL_HOLD_FRAMES: usize = 32;

/// A damaged or cut tail (a stream copy dropped the reference of the last B-frames, a hardware decoder drops what it cannot
/// build) leaves pictures that a decoder which has run to the end of the file never hands out. An export or a capture must
/// not fail on them: the last decodable picture stays on screen, as it does when a camera stops. Returns the index of the
/// picture to hold (the last one decoded near the end; a damaged tail may still hand out pictures after a hole, those
/// stand in too) when every `missing` frame lies within [`TAIL_HOLD_FRAMES`] of the last of `count` frames; `None` for a
/// hole in the middle of a file, or when nothing near the end decoded, which stays an error.
pub fn tail_hold_source(
    missing: impl IntoIterator<Item = usize>,
    count: usize,
    last_decoded: Option<usize>,
) -> Option<usize> {
    let first_missing = missing.into_iter().min()?;
    let last = last_decoded?;
    (first_missing + TAIL_HOLD_FRAMES >= count).then_some(last)
}

/// Called with each frame as soon as it is decoded (decode order, on any thread).
pub type FrameSink = Box<dyn Fn(DecodedFrame) + Send + Sync>;

/// Asked between pictures of a running decode: true = the caller does not want the rest any more.
pub type StopCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// How many frames from the start of a file a decoder may hold its first decodable picture for pictures it cannot produce.
pub const HEAD_HOLD_FRAMES: usize = TAIL_HOLD_FRAMES;

/// A file cut inside an open GOP (another tool's stream copy) starts with leading pictures that reference a GOP the file
/// does not contain: they cannot be built, and an export or the player must not fail on them. The first decodable
/// picture stays on screen for them (the mirror of [`tail_hold_source`]). Returns the index of the picture to hold
/// (`first_decoded`) when every `missing` frame lies before it and within [`HEAD_HOLD_FRAMES`] of the first frame; `None`
/// for a hole later in the file or when nothing decoded, which stays an error.
pub fn head_hold_source(missing: impl IntoIterator<Item = usize>, first_decoded: Option<usize>) -> Option<usize> {
    let first = first_decoded?;
    let last_missing = missing.into_iter().max()?;
    (last_missing < first && last_missing <= HEAD_HOLD_FRAMES).then_some(first)
}

/// The one head-hold rule both decoders (FFmpeg, VideoToolbox) call: removes from `wanted` every frame before the first
/// decoded picture (`head`: its index and the picture) that [`head_hold_source`] allows to be held, and returns the held
/// copies, each at its own slot (`timing` gives a slot's `(pts, duration)`), in index order. Nothing is removed (an empty
/// result) for a hole later in the file or when nothing decoded yet.
pub fn settle_head_hold(
    wanted: &mut std::collections::HashSet<usize>,
    head: Option<&(usize, DecodedFrame)>,
    timing: impl Fn(usize) -> (Time, Time),
) -> Vec<(usize, DecodedFrame)> {
    let Some((first, held)) = head else { return Vec::new() };
    let mut missing: Vec<usize> = wanted.iter().copied().filter(|i| i < first).collect();
    if head_hold_source(missing.iter().copied(), Some(*first)).is_none() {
        return Vec::new();
    }
    missing.sort_unstable();
    missing
        .into_iter()
        .map(|i| {
            wanted.remove(&i);
            let (pts, duration) = timing(i);
            (i, held.held_at(pts, duration))
        })
        .collect()
}

/// A decoder of one video track. Cancelling a decode = dropping its future (Swift: `Task` cancellation).
pub trait VideoDecoding: Send + Sync {
    fn info(&self) -> &VideoTrackInfo;
    fn is_hardware(&self) -> bool;

    /// The caller turned one decoded picture into pixels (`ok`) or could not (a failed GPU download). A hardware decoder
    /// whose downloads keep failing reports that as an error of its next decode. Default: ignored.
    fn report_download(&self, _ok: bool) {}

    /// Presentation index of the frame whose sample the hardware answered the last `DecodeFailed` for (the earliest one in
    /// decode order), when the backend knows it. It may lie before the asked range: a pre-roll sample of an earlier GOP.
    /// Default: unknown.
    fn failed_frame(&self) -> Option<usize> {
        None
    }

    /// Decodes presentation frames `range` and returns them in PTS order (entries with zero duration, which the edit
    /// list does not show, are left out). Continues from the previous call without
    /// reseeking when `range` starts right after the last decoded frame (forward playback).
    fn decode(&self, range: RangeInclusive<usize>) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>>;

    /// Same as `decode`, and additionally hands each frame of `range` to `deliver` as soon as it is decoded (decode
    /// order, on any thread), so a caller can show the target of a long GOP before the job ends. The returned array
    /// holds only the frames that were not delivered early (carried over from a previous call, or a decoder without early
    /// delivery): a delivered frame belongs to the caller and is not held until the job ends (a long GOP of 4K frames).
    /// Default: nothing is delivered early.
    fn decode_deliver(
        &self,
        range: RangeInclusive<usize>,
        _deliver: FrameSink,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        self.decode(range)
    }

    /// As `decode_deliver`; frames of `range` before `needed_from` may be left out (a seek: a decoder that can skips
    /// pictures nothing references before the target, so the target arrives sooner). Default: ignores the hint.
    fn decode_needed_from(
        &self,
        range: RangeInclusive<usize>,
        _needed_from: Option<usize>,
        deliver: FrameSink,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        self.decode_deliver(range, deliver)
    }

    /// As `decode_needed_from`, and a decoder that can asks `stop` between pictures: once it says yes the decode ends
    /// early (Ok, with whatever was not delivered left out) and the decoder forgets its stream position, so the next
    /// call seeks. Default: runs to the end (a decoder that cannot stop).
    fn decode_until(
        &self,
        range: RangeInclusive<usize>,
        needed_from: Option<usize>,
        deliver: FrameSink,
        _stop: StopCheck,
    ) -> BoxFuture<'_, Result<Vec<DecodedFrame>, MediaError>> {
        self.decode_needed_from(range, needed_from, deliver)
    }

    fn invalidate(&self);
}

/// H.264 access units in AVCC form (length-prefixed NAL units).
pub enum H264NAL {}

impl H264NAL {
    /// True when the sample has at least one coded slice and no slice is used for reference (`nal_ref_idc` 0 on every
    /// slice NAL, types 1-5): no other picture depends on it, decoding can skip it. Anything malformed: false.
    pub fn is_disposable(bytes: &[u8], length_size: usize) -> bool {
        if !(1..=4).contains(&length_size) {
            return false;
        }
        let mut i = 0;
        let mut slices = 0;
        while i < bytes.len() {
            if bytes.len() - i < length_size + 1 {
                return false;
            }
            let mut len = 0usize;
            for k in 0..length_size {
                len = len << 8 | usize::from(bytes[i + k]);
            }
            let h = bytes[i + length_size];
            if len < 1 || bytes.len() - (i + length_size) < len {
                return false;
            }
            let ty = h & 0x1F;
            if (1..=5).contains(&ty) {
                if h & 0x60 != 0 {
                    return false;
                }
                slices += 1;
            }
            i += length_size + len;
        }
        slices > 0
    }
}

/// VT destination size divisor (Program monitor quality popup).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecodeScale {
    Full,
    Half,
    Quarter,
}

impl DecodeScale {
    pub fn divisor(self) -> i64 {
        match self {
            DecodeScale::Full => 1,
            DecodeScale::Half => 2,
            DecodeScale::Quarter => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sq_frame::sqframe::{SQFrameColorSpace, SQFrameStorage};
    use std::sync::Arc;

    #[test]
    fn a_tail_that_never_decoded_holds_the_last_good_picture() {
        assert_eq!(tail_hold_source(1194..=1199, 1200, Some(1193)), Some(1193));
        assert_eq!(tail_hold_source([1197, 1199], 1200, Some(1196)), Some(1196));
        assert_eq!(tail_hold_source([1190], 1200, Some(1195)), Some(1195));
        // A hole in the middle, or nothing decoded at all, stays an error.
        assert_eq!(tail_hold_source([500], 1200, Some(499)), None);
        assert_eq!(tail_hold_source([1190], 1200, None), None);
        assert_eq!(tail_hold_source(std::iter::empty(), 1200, Some(3)), None);
    }

    #[test]
    fn the_head_hold_settles_the_leading_frames_in_order_and_leaves_the_rest() {
        let frame = SQFrame::new(
            2,
            2,
            SQFramePixelFormat::Nv12,
            SQFrameColorSpace::Unspecified,
            Time::new(3, 30),
            Arc::new(NoStorage),
        );
        let head = (3, DecodedFrame::new(Id::from_u128(1), Time::new(1, 30), frame));
        let timing = |i: usize| (Time::new(i as i64, 30), Time::new(1, 30));
        let mut wanted: std::collections::HashSet<usize> = (0..=6).collect();
        let held = settle_head_hold(&mut wanted, Some(&head), timing);
        assert_eq!(
            held.iter().map(|(i, f)| (*i, f.pts())).collect::<Vec<_>>(),
            (0..3).map(|i| (i, Time::new(i as i64, 30))).collect::<Vec<_>>()
        );
        assert_eq!(wanted.len(), 4, "frames from the first decoded picture on stay wanted");
        // A hole later in the file (a missing frame past the head zone) and no picture yet settle nothing.
        let mut hole: std::collections::HashSet<usize> = [100].into();
        assert!(settle_head_hold(&mut hole, Some(&(200, head.1.clone())), timing).is_empty() && hole.len() == 1);
        assert!(settle_head_hold(&mut wanted, None, timing).is_empty());
    }

    #[test]
    fn a_held_picture_takes_the_slot_of_the_frame_it_stands_in_for() {
        let frame = SQFrame::new(
            2,
            2,
            SQFramePixelFormat::Nv12,
            SQFrameColorSpace::Unspecified,
            Time::new(5, 30),
            Arc::new(NoStorage),
        );
        let held =
            DecodedFrame::new(Id::from_u128(1), Time::new(1, 30), frame).held_at(Time::new(7, 30), Time::new(2, 30));
        assert_eq!((held.pts(), held.duration), (Time::new(7, 30), Time::new(2, 30)));
    }

    struct NoStorage;
    impl SQFrameStorage for NoStorage {}

    /// AVCC sample of NAL units: each tuple is the NAL header byte and payload length.
    fn avcc(nals: &[(u8, usize)], length_size: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for &(h, n) in nals {
            let len = n + 1;
            for k in (0..length_size).rev() {
                out.push(((len >> (8 * k)) & 0xFF) as u8);
            }
            out.push(h);
            out.extend(vec![0xAB; n]);
        }
        out
    }

    #[test]
    fn h264_disposable_needs_every_slice_unreferenced() {
        let check = |b: &[u8]| H264NAL::is_disposable(b, 4);
        // nal_ref_idc 0 slice (type 1): disposable; SEI (6) / AUD (9) around it do not matter.
        assert!(check(&avcc(&[(0x09, 1), (0x06, 5), (0x01, 40)], 4)));
        // Reference slice (nal_ref_idc 2, type 1) and IDR (0x65).
        assert!(!check(&avcc(&[(0x41, 40)], 4)));
        assert!(!check(&avcc(&[(0x65, 40)], 4)));
        // Two slices, one referenced: not disposable.
        assert!(!check(&avcc(&[(0x01, 20), (0x21, 20)], 4)));
        // No slice at all, empty, truncated length: never disposable (decode it).
        assert!(!check(&avcc(&[(0x06, 5)], 4)));
        assert!(!check(&[]));
        assert!(!check(&[0, 0, 0, 200, 0x01]));
        // 2-byte lengths.
        assert!(H264NAL::is_disposable(&avcc(&[(0x01, 300)], 2), 2));
        assert!(!H264NAL::is_disposable(&avcc(&[(0x01, 3)], 4), 5));
    }

    #[test]
    fn byte_cost_follows_the_pixel_format() {
        let frame = |f: SQFramePixelFormat| {
            let sq = SQFrame::new(8, 4, f, SQFrameColorSpace::Unspecified, Time::new(1, 30), Arc::new(NoStorage));
            DecodedFrame::new(Id::from_u128(1), Time::new(1, 30), sq)
        };
        assert_eq!(frame(SQFramePixelFormat::Nv12).byte_cost(), 48);
        assert_eq!(frame(SQFramePixelFormat::P010).byte_cost(), 96);
        assert_eq!(frame(SQFramePixelFormat::P210).byte_cost(), 128);
        assert_eq!(frame(SQFramePixelFormat::Bgra8).byte_cost(), 128);
        assert_eq!(frame(SQFramePixelFormat::Rgba16f).byte_cost(), 256);
        assert_eq!(frame(SQFramePixelFormat::Rgba32f).byte_cost(), 512);
        assert_eq!(frame(SQFramePixelFormat::Other(7)).byte_cost(), 128);
        assert_eq!(frame(SQFramePixelFormat::Nv12).pts(), Time::new(1, 30));
    }

    #[test]
    fn decode_scale_divisors() {
        assert_eq!([DecodeScale::Full, DecodeScale::Half, DecodeScale::Quarter].map(DecodeScale::divisor), [1, 2, 4]);
    }
}
