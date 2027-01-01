// SPDX-License-Identifier: GPL-3.0-or-later
//! The playing preview works on a layer at about the size it is shown at (`compositor::work_size`). Compared at monitor size:
//! the picture as it is now, against the same preview with every layer worked on at its full size, and against the paused
//! picture brought down to the monitor.

use super::{Inputs, LayerSource, ProgramCompositor, RenderOptions, Source, WarpMap};
use crate::color::pipeline::ColorPipeline;
use crate::color::pipeline_from_clip_color;
use crate::compositor::gpu_test_support::gpu;
use sq_core_effects::effects_evaluation::{ClipEffects, DropShadow, EffectSegment};
use sq_core_effects::evaluation::LayerRequest;
use sq_core_effects::preview_scale::scale_format;
use sq_core_model::{BasicCorrection, ClipColor, ColorEffect, ColorSpaceID, SequenceFormat, VideoTrackInfo};
use sq_core_time::{Id, Time, Vec2};
use sq_frame::sqframe::{SQFrame, SQFrameColorSpace, SQFramePixelFormat};
use std::sync::Arc;

pub(super) const W: usize = 1920;
pub(super) const H: usize = 1080;

fn hash(x: i64, y: i64) -> f32 {
    let mut h = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263)) as u32;
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 0xffff) as f32 / 65535.0
}

pub(super) fn noise(x: f32, y: f32) -> f32 {
    let (i, j) = (x.floor(), y.floor());
    let (u, v) = (x - i, y - j);
    let (u, v) = (u * u * (3.0 - 2.0 * u), v * v * (3.0 - 2.0 * v));
    let at = |a: f32, b: f32| hash((i + a) as i64, (j + b) as i64);
    let (t, b) = (at(0.0, 0.0) * (1.0 - u) + at(1.0, 0.0) * u, at(0.0, 1.0) * (1.0 - u) + at(1.0, 1.0) * u);
    t * (1.0 - v) + b * v
}

/// A picture like a camera's: detail down to about two pixels, hard edges, thin lines and colored areas.
pub(super) fn picture() -> SQFrame {
    frame_of(|fx, fy| {
        let (x, y) = (fx as usize, fy as usize);
        let mut v = 0.0;
        for (size, share) in [(96.0, 0.4), (24.0, 0.25), (7.0, 0.2), (2.5, 0.15)] {
            v += noise(fx / size, fy / size) * share;
        }
        if (fx * 0.8 + fy * 0.3) as i64 % 160 < 3 {
            v = 0.95; // branches, cables
        }
        if (x / 240 + y / 180) % 5 == 0 {
            v = if (x / 9) % 2 == 0 { 0.15 } else { 0.85 }; // a fence
        }
        v
    })
}

/// A picture with this brightness (0...1) at each pixel, over soft colors.
pub(super) fn frame_of(luma: impl Fn(f32, f32) -> f32) -> SQFrame {
    let mut bytes = Vec::with_capacity(W * H * 3 / 2);
    for y in 0..H {
        for x in 0..W {
            bytes.push((16.0 + 219.0 * luma(x as f32, y as f32).clamp(0.0, 1.0)) as u8);
        }
    }
    for y in 0..H / 2 {
        for x in 0..W / 2 {
            bytes.push((128.0 + 60.0 * (noise(x as f32 / 40.0, y as f32 / 40.0) - 0.5)) as u8);
            bytes.push((128.0 - 60.0 * (noise(x as f32 / 55.0 + 9.0, y as f32 / 55.0) - 0.5)) as u8);
        }
    }
    let planes = Arc::new(super::CpuPlanes { bytes: bytes.into() });
    SQFrame::new(W, H, SQFramePixelFormat::Nv12, SQFrameColorSpace::Rec709, Time::ZERO, planes)
}

fn info() -> VideoTrackInfo {
    VideoTrackInfo {
        width: W as i64,
        height: H as i64,
        codec: "h264".into(),
        bit_depth: 8,
        chroma: "4:2:0".into(),
        nominal_frame_duration: Time::new(1, 25),
        is_variable_frame_rate: false,
        color_primaries: None,
        transfer: None,
        matrix: None,
        rotation: 0,
        pixel_aspect: sq_core_model::PixelAspect::square(),
        pixel_aspect_override: None,
        field_order: None,
        deinterlace_off: false,
    }
}

/// A 9:16 sequence of a quarter of 1080 x 1920 px area, so that this picture fills it as a 4K clip fills the real one.
pub(super) fn vertical() -> SequenceFormat {
    let mut f = SequenceFormat::new(Time::new(1, 25));
    (f.width, f.height) = (540, 960);
    f
}

pub(super) fn grade() -> Arc<ColorPipeline> {
    let mut effect = ColorEffect::new(1, None);
    effect.basic = BasicCorrection { exposure: 0.4, contrast: 25.0, saturation: 120.0, ..BasicCorrection::default() };
    let color = ClipColor::new(Some(ColorSpaceID::Rec709), false, vec![effect]);
    Arc::new(pipeline_from_clip_color(&color, Id::NIL, None, None))
}

/// A steady camera's map: the middle 90 %, turned a little.
pub(super) fn steady() -> Arc<WarpMap> {
    let mut m = WarpMap::identity(96, 54);
    let (c, s) = (0.9 * 0.02f32.cos(), 0.9 * 0.02f32.sin());
    for (n, t) in m.texels.iter_mut().enumerate() {
        let (x, y) = (((n % 96) as f32 + 0.5) / 96.0 - 0.5, ((n / 96) as f32 + 0.5) / 54.0 - 0.5);
        *t = [0.5 + c * x - s * y * 9.0 / 16.0, 0.5 + c * y + s * x * 16.0 / 9.0, 1.0, 0.0];
    }
    Arc::new(m)
}

pub(super) struct Scene {
    pub(super) pc: ProgramCompositor,
    pub(super) frame: SQFrame,
    pub(super) grade: Arc<ColorPipeline>,
    pub(super) map: Option<Arc<WarpMap>>,
}

impl Scene {
    pub(super) fn shoot(&mut self, r: &LayerRequest, f: &SequenceFormat, preview: bool) -> Vec<u8> {
        let source = |l: &LayerRequest| {
            LayerSource::Media(Source {
                media: l.media,
                index: 1,
                frame: self.frame.clone(),
                info: info(),
                proxy: false,
                divisor: 1,
                gyro: self.map.clone(),
            })
        };
        let grade = |_: &LayerRequest| Some(Arc::clone(&self.grade));
        let inputs = Inputs { grade: &grade, split: None, mattes: None, source: &source };
        let options = RenderOptions { readback: true, preview, ..RenderOptions::default() };
        let frame = self.pc.render(std::slice::from_ref(r), f, &options, &inputs).expect("render");
        self.pc.download_rgba8(frame).expect("download")
    }
}

/// `px` (`w` wide) brought to `tw` x `th` by area.
pub(super) fn area(px: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(tw * th * 4);
    let (rx, ry) = (w as f64 / tw as f64, h as f64 / th as f64);
    let spans = |i: usize, r: f64, n: usize| -> Vec<(usize, f64)> {
        let (a, b) = (i as f64 * r, (i + 1) as f64 * r);
        (a as usize..(b.ceil() as usize).min(n))
            .map(|k| (k, (b.min(k as f64 + 1.0) - a.max(k as f64)).max(0.0)))
            .collect()
    };
    for y in 0..th {
        let ys = spans(y, ry, h);
        for x in 0..tw {
            let xs = spans(x, rx, w);
            for c in 0..4 {
                let (mut sum, mut weight) = (0.0, 0.0);
                for (j, wy) in &ys {
                    for (i, wx) in &xs {
                        sum += f64::from(px[(j * w + i) * 4 + c]) * wx * wy;
                        weight += wx * wy;
                    }
                }
                out.push((sum / weight).round() as u8);
            }
        }
    }
    out
}

pub(super) fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let e: f64 = a.iter().zip(b).map(|(x, y)| (f64::from(*x) - f64::from(*y)).powi(2)).sum::<f64>() / a.len() as f64;
    if e == 0.0 { 99.0 } else { 10.0 * (255.0f64.powi(2) / e).log10() }
}

/// How much detail there is: the mean difference of neighbors, green.
pub(super) fn detail(px: &[u8], w: usize) -> f64 {
    let g = |i: usize| f64::from(px[i * 4 + 1]);
    let n = px.len() / 4;
    (0..n - w).filter(|i| i % w != w - 1).map(|i| (g(i) - g(i + 1)).abs() + (g(i) - g(i + w)).abs()).sum::<f64>()
        / n as f64
}

pub(super) fn chain(blur: f64) -> ClipEffects {
    let shadow =
        DropShadow { color: [0.0; 3], opacity: 0.6, dx: 20.0, dy: 30.0, sigma: 12.0, spread: 0.0, shadow_only: false };
    ClipEffects {
        segments: vec![
            EffectSegment { blur_after: blur, ..EffectSegment::default() },
            EffectSegment { shadow: Some(shadow), ..EffectSegment::default() },
            EffectSegment::default(),
        ],
        ..ClipEffects::default()
    }
}

#[test]
fn a_preview_at_the_working_size_is_as_sharp_as_one_at_the_full_size() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let mut scene =
        Scene { pc: ProgramCompositor::new(&gpu).expect("compositor"), frame: picture(), grade: grade(), map: None };
    let f = vertical();
    for (name, map, effects) in [
        ("grade", None, None),
        ("stabilised", Some(steady()), None),
        ("chain, soft", None, Some(chain(1.0))),
        ("chain, shadow", None, Some(chain(0.0))),
    ] {
        scene.map = map;
        for (scale, shift, turn) in [(0.889, 0.0, 0.0), (0.6, 7.3, 0.0), (0.889, 3.7, 2.0)] {
            let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
            r.transform.scale = Vec2::new(scale, scale);
            r.transform.position = Vec2::new(shift, -shift);
            r.transform.rotation = turn;
            if let Some(e) = &effects {
                r.effects = e.clone();
            }
            let paused = scene.shoot(&r, &f, false);
            for k in [0.45, 0.55, 0.62, 0.7, 0.8, 0.9] {
                let small = scale_format(&f, k);
                let (w, h) = (small.width as usize, small.height as usize);
                let q = r.scaled(k).expect("scalable");
                let now = scene.shoot(&q, &small, false);
                let new = scene.shoot(&q, &small, true);
                let down = area(&paused, 540, 960, w, h);
                let sharp = detail(&new, w) / detail(&down, w);
                let (before, after) = (psnr(&now, &down), psnr(&new, &down));
                let largest = new.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                sq_os::errln!(
                    "{name}, scale {scale}, turn {turn}, monitor {k}: detail {sharp:.3} of the paused picture (full size {:.3}); \
                     {after:.1} dB to it (full size {before:.1}); largest difference to the full size {largest}",
                    detail(&now, w) / detail(&down, w),
                );
                let whole = effects.is_none();
                if whole && scale * k <= 0.5 {
                    continue; // at exactly the size it is shown at, as before this rule (`tests_preview`)
                }
                assert!(sharp >= if whole { 0.99 } else { 0.94 }, "{name} {scale} {turn} {k}: softer, {sharp:.3}");
                assert!(after >= before.min(39.5) - 1.5, "{name} {scale} {turn} {k}: {after:.1} dB, was {before:.1}");
            }
        }
    }
}

/// The same frame again is not graded again and looks the same; another grade, map or picture is.
#[test]
fn an_unchanged_frame_is_not_graded_again() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let f = vertical();
    for preview in [false, true] {
        for (map, effects) in [(None, None), (Some(steady()), None), (Some(steady()), Some(chain(3.0)))] {
            for scale in [0.889, 0.3] {
                let mut scene = Scene {
                    pc: ProgramCompositor::new(&gpu).expect("compositor"),
                    frame: picture(),
                    grade: grade(),
                    map: map.clone(),
                };
                let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
                r.transform.scale = Vec2::new(scale, scale);
                r.effects = effects.clone().unwrap_or_default();
                let case = format!("preview {preview} map {} chain {} scale {scale}", map.is_some(), effects.is_some());
                let first = scene.shoot(&r, &f, preview);
                assert_eq!(scene.pc.compositor_mut().grades(), 1, "{case}");
                assert!(scene.shoot(&r, &f, preview) == first, "{case}: another picture");
                assert_eq!(scene.pc.compositor_mut().grades(), 0, "{case}: graded again");
                scene.grade = grade();
                scene.shoot(&r, &f, preview);
                assert_eq!(scene.pc.compositor_mut().grades(), 1, "{case}: another grade");
                scene.frame = picture();
                scene.shoot(&r, &f, preview);
                assert_eq!(scene.pc.compositor_mut().grades(), 1, "{case}: another picture");
                if map.is_some() {
                    scene.map = Some(steady());
                    scene.shoot(&r, &f, preview);
                    assert_eq!(scene.pc.compositor_mut().grades(), 1, "{case}: another map");
                }
            }
        }
    }
}

/// Play and pause on the same frame: neither takes the other's graded picture for its own.
#[test]
fn a_paused_picture_is_the_same_before_and_after_playing() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let f = vertical();
    for (map, effects) in [(None, None), (Some(steady()), None), (Some(steady()), Some(chain(3.0)))] {
        for scale in [0.95, 0.889, 0.7, 0.3] {
            let scene = || Scene {
                pc: ProgramCompositor::new(&gpu).expect("compositor"),
                frame: picture(),
                grade: grade(),
                map: map.clone(),
            };
            let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
            r.transform.scale = Vec2::new(scale, scale);
            r.effects = effects.clone().unwrap_or_default();
            let (paused, playing) = (scene().shoot(&r, &f, false), scene().shoot(&r, &f, true));
            let mut one = scene();
            for preview in [false, true, false, true] {
                let expected = if preview { &playing } else { &paused };
                let got = one.shoot(&r, &f, preview);
                let case = format!("map {} scale {scale} preview {preview}", map.is_some());
                if preview {
                    // Playing may draw the paused frame's full-size grade.
                    assert!(psnr(&got, expected) > 30.0, "{case}: {:.1} dB", psnr(&got, expected));
                } else {
                    assert!(got == *expected, "{case}: another paused picture");
                }
            }
        }
    }
}
