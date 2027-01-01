// SPDX-License-Identifier: GPL-3.0-or-later
//! The graded pictures of the last frame. A frame that is composited again with the same picture, warp, grade and size (a
//! 25 fps clip on a 60 Hz sequence, a title moving above a still picture, a parameter dragged while paused) draws the
//! graded texture it already has. Kept is the texture itself, never a warped layer's planes: those go back to the pool.

use super::uniforms::Uniforms;
use crate::color::pipeline::ColorPipeline;
use crate::program::WarpMap;
use sq_frame::sqframe::SQFrameStorage;
use sq_gpu::frames::{GpuTexture, PooledTexture};
use std::sync::{Arc, Weak};

/// More graded layers than this in one frame are graded each time (a 4K half-float picture is 66 MB).
const KEPT: usize = 4;

/// Which picture a layer shows: the decoded frame (or a still's pixels) and the warp map it went through. Weak: naming a
/// picture keeps nothing alive, and an address with a `Weak` on it is not given to another allocation.
#[derive(Clone)]
pub struct PictureIdentity {
    frame: Option<Weak<dyn SQFrameStorage>>,
    still: Option<Weak<Vec<u8>>>,
    map: Option<Weak<WarpMap>>,
}

fn same<T: ?Sized>(a: &Option<Weak<T>>, b: &Option<Weak<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => std::ptr::addr_eq(a.as_ptr(), b.as_ptr()),
        (None, None) => true,
        _ => false,
    }
}

impl PictureIdentity {
    pub fn frame(storage: &Arc<dyn SQFrameStorage>, map: Option<&Arc<WarpMap>>) -> PictureIdentity {
        PictureIdentity { frame: Some(Arc::downgrade(storage)), still: None, map: map.map(Arc::downgrade) }
    }

    pub fn still(pixels: &Arc<Vec<u8>>) -> PictureIdentity {
        PictureIdentity { frame: None, still: Some(Arc::downgrade(pixels)), map: None }
    }

    fn is(&self, o: &PictureIdentity) -> bool {
        same(&self.frame, &o.frame) && same(&self.still, &o.still) && same(&self.map, &o.map)
    }
}

struct Kept {
    picture: PictureIdentity,
    pipeline: Weak<ColorPipeline>,
    /// How the planes were read (matrix, range, alpha, turn).
    reading: Vec<u32>,
    /// The whole picture, not what one placement shows of it.
    whole: bool,
    texture: PooledTexture,
    used: bool,
    /// The commands that fill the texture were submitted.
    filled: bool,
}

#[derive(Default)]
pub struct KeptGrades {
    kept: Vec<Kept>,
}

/// What the conversion reads of the uniforms. A picture read straight onto canvas pixels (`linearize` off) also depends on its
/// placement; a whole picture does not.
fn reading(u: &Uniforms) -> Vec<u32> {
    let m = u.m.iter().flatten().chain(&u.range).map(|v| v.to_bits());
    let mut out: Vec<u32> = m.chain([u.mode, u.alpha_mode, u.quarter]).collect();
    if u.linearize == 0 {
        let at = [u.canvas, u.size, u.position, u.anchor, u.scale];
        out.extend(at.iter().flatten().map(|v| v.to_bits()));
    }
    out
}

impl KeptGrades {
    pub(super) fn find(
        &mut self,
        picture: &PictureIdentity,
        pipeline: &Arc<ColorPipeline>,
        u: &Uniforms,
        size: (i64, i64),
    ) -> Option<GpuTexture> {
        let reading = reading(u);
        let k = self.kept.iter_mut().find(|k| {
            k.picture.is(picture)
                && std::ptr::eq(k.pipeline.as_ptr(), Arc::as_ptr(pipeline))
                && k.reading == reading
                && (i64::from(k.texture.width()), i64::from(k.texture.height())) == size
        })?;
        k.used = true;
        Some(GpuTexture::clone(&k.texture))
    }

    /// Whether this whole graded picture is kept at `size`: the caller may then leave out the warp.
    pub(super) fn has(&self, picture: &PictureIdentity, pipeline: &Arc<ColorPipeline>, size: (i64, i64)) -> bool {
        self.kept.iter().any(|k| {
            k.whole
                && k.picture.is(picture)
                && std::ptr::eq(k.pipeline.as_ptr(), Arc::as_ptr(pipeline))
                && (i64::from(k.texture.width()), i64::from(k.texture.height())) == size
        })
    }

    pub(super) fn has_room(&self) -> bool {
        self.kept.iter().filter(|k| k.used).count() < KEPT
    }

    pub(super) fn keep(
        &mut self,
        picture: &PictureIdentity,
        pipeline: &Arc<ColorPipeline>,
        u: &Uniforms,
        texture: PooledTexture,
    ) {
        let (picture, pipeline) = (picture.clone(), Arc::downgrade(pipeline));
        self.kept.push(Kept {
            picture,
            pipeline,
            reading: reading(u),
            whole: u.linearize != 0,
            texture,
            used: true,
            filled: false,
        });
    }

    /// A frame begins: what a frame that ended in an error left was never drawn.
    pub(super) fn begin_frame(&mut self) {
        self.kept.retain(|k| k.filled);
        self.kept.iter_mut().for_each(|k| k.used = false);
    }

    /// The frame is submitted: what it did not draw goes back to the pool.
    pub(super) fn end_frame(&mut self) {
        self.kept.retain(|k| k.used);
        self.kept.iter_mut().for_each(|k| k.filled = true);
    }

    pub(super) fn clear(&mut self) {
        self.kept.clear();
    }
}
