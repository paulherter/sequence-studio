//! What the sub-frame copies of one shutter share (`RenderNode::Shutter`): the converted and graded picture, a nested
//! clip's image and the finished effect chain are rendered for the first copy and drawn by the others, which differ only in
//! their placement (position, anchor, scale, rotation, tilt, opacity). Nothing is resampled: a copy draws the very texture
//! it would have rendered for itself, so the sum is bit-equal to n separate renders. What does depend on the placement is
//! part of the key, so those copies render their own:
//! - the chain's working size (`effect_chain_factor`), when the scale passes 50 % inside the shutter: one chain per size;
//! - an effect limited by a Picture mask: that mask lies on the canvas, so the effect moves over the layer: a chain per copy.
//!
//! One case is not bit-equal, and only in a playing preview (`GpuCompositor::preview_reduce`): there a picture is graded at
//! the size it is shown at, and the copies of a growing layer share the largest of their sizes (see `shown_size`).

use sq_core_model::ClipTransform;
use sq_gpu::frames::GpuTexture;

use super::gpu_compositor::Draw;
use super::uniforms::Uniforms;
use super::work_size::{MARGIN, work_size};

/// What a finished effect chain depends on besides the layer itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainKey {
    /// The chain works at half size because of this copy's scale.
    pub half: bool,
    /// The bits of the placement, when a pass of the chain reads it.
    pub placement: Option<Vec<u32>>,
}

/// One finished chain: the last draw before the clip masks, the look pass and Gate Weave.
pub struct SharedChain {
    pub key: ChainKey,
    pub draw: Draw,
    /// The camera distance of a tilted copy follows the size of `draw` (the chain grew the picture).
    pub refocus: bool,
    /// The picture after the look pass (grain, scanlines, ...).
    pub look: Option<GpuTexture>,
}

impl SharedChain {
    /// The draw placed as the copy `placed`.
    pub fn placed(&self, placed: &Uniforms) -> Draw {
        let mut d = self.draw.clone();
        d.u.place_like(placed);
        if self.refocus && d.u.tilt[2] > 0.0 {
            d.u.tilt[2] = d.u.tilt_focal();
        }
        d
    }
}

/// The pictures one shutter's copies share; lives for one node of one render.
#[derive(Default)]
pub struct SharedCopies {
    /// The shutter's placements. While a preview plays, the grade runs once at the largest size one of them needs.
    pub samples: Vec<ClipTransform>,
    /// The converted picture: graded, frame-blended or through a temporal filter.
    pub(super) mid: Option<GpuTexture>,
    /// The nested clip's children, composited.
    pub(super) group: Option<GpuTexture>,
    pub chains: Vec<SharedChain>,
}

impl SharedCopies {
    pub fn new(samples: &[ClipTransform]) -> SharedCopies {
        SharedCopies { samples: samples.to_vec(), ..SharedCopies::default() }
    }

    /// `work_size` for all copies: the largest one, `None` (the full size) as soon as one copy needs that.
    pub(super) fn shown_size(&self, texture: (i64, i64), native: (i64, i64)) -> Option<(i64, i64)> {
        work_size(&self.samples, texture, native, MARGIN, false)
    }
}
