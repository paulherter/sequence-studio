// SPDX-License-Identifier: GPL-3.0-or-later
//! Clips nobody can see: the engine neither decodes nor draws what lies under an opaque picture that fills the canvas. The
//! geometry is `LayerOcclusion`'s; here is what only playback knows: which pictures are opaque and how large their layer is
//! drawn. A stabilised clip covers like any other: what its warp leaves free is opaque black (`tests_hidden.rs` proves it).

use sq_core_effects::evaluation::layer_occlusion::Picture as CoverSize;
use sq_core_model::VideoTrackInfo;
use sq_frame::sqframe::SQFramePixelFormat;

/// `SQ_PLAYBACK_CULL=0` draws and decodes everything (A/B).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SQ_PLAYBACK_CULL").is_none_or(|v| v != "0"))
}

/// Two-plane YCbCr carries no alpha; every other format may.
pub(crate) fn is_opaque(f: SQFramePixelFormat) -> bool {
    use SQFramePixelFormat::{Nv12, Nv12FullRange, P010, P010FullRange, P210, P210FullRange};
    matches!(f, Nv12 | Nv12FullRange | P010 | P010FullRange | P210 | P210FullRange)
}

/// The size a file's layer is drawn at for Scale 1 (as `GpuCompositor::frame_draw`: the track's size, turned upright).
pub(crate) fn drawn_size(info: &VideoTrackInfo) -> CoverSize {
    let (width, height) =
        if (info.rotation / 90) & 1 == 1 { (info.height, info.width) } else { (info.width, info.height) };
    CoverSize { width, height }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pictures_without_an_alpha_channel_are_opaque() {
        assert!(is_opaque(SQFramePixelFormat::Nv12) && is_opaque(SQFramePixelFormat::P210FullRange));
        assert!(!is_opaque(SQFramePixelFormat::Rgba8) && !is_opaque(SQFramePixelFormat::Ayuv16));
        assert!(!is_opaque(SQFramePixelFormat::Other(1)));
    }

    #[test]
    fn a_turned_track_is_measured_upright() {
        let mut i = super::super::testkit::track_info();
        (i.width, i.height, i.rotation) = (3840, 2160, 90);
        assert_eq!(drawn_size(&i), CoverSize { width: 2160, height: 3840 });
        i.rotation = 180;
        assert_eq!(drawn_size(&i), CoverSize { width: 3840, height: 2160 });
    }
}
