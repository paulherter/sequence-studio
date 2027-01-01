// SPDX-License-Identifier: GPL-3.0-or-later
//! Motion blur while playing: only as many shutter samples as the monitor can show. A paused picture and the export keep
//! every sample (they never come here).
//!
//! The rule works on the way the picture travels between two neighboring samples, in monitor pixels, at the point that
//! travels farthest:
//! - the fewest samples that lie at most `SMOOTH_STEP` (half a pixel) apart. The picture is filtered over 1 px, so such
//!   copies overlap and no separate image can show;
//! - where that needs more than 8, 8 are enough as long as they lie at most `CAPPED_STEP` (1 px) apart: each pixel
//!   still gets a copy of its own;
//! - a faster motion keeps every sample. The Swift app always stopped at 8, which on a 360 degree shutter pulls the copies
//!   twice as far apart as in the paused picture: they become separate images. The compositor renders a layer once however
//!   many samples it has (`SharedCopies` in sq-render), so a sample is one textured quad.
//!
//! Every sample left stands in the middle of the samples it replaces (`resampled`). Picking some of them, first and last
//! included, would give the two ends more weight and draw a wider blur than the paused picture has.
//!
//! A hard 8 stays where a sample is still expensive: an effect limited by a Picture mask renders per sample.

use std::borrow::Cow;

use sq_core_model::{Affine2, ClipTransform, MaskSource, SequenceFormat};
use sq_core_time::{Time, Vec2};

use crate::effect_transform_stage::MotionBlurSamples;
use crate::effects_evaluation::ClipEffects;
use crate::evaluation::LayerRequest;

/// Largest way between two samples, monitor px, that always looks continuous.
const SMOOTH_STEP: f64 = 0.5;
/// Largest way between two samples when `PLAYBACK_MAX_SAMPLES` are drawn although `SMOOTH_STEP` asks for more.
const CAPPED_STEP: f64 = 1.0;
/// Largest change of the layer's mean opacity by leaving samples out (half a step of an 8 bit picture).
const OPACITY_STEP: f64 = 0.5 / 255.0;

/// How far each sample lies along the way of the point that travels farthest (`[0]` = 0), one list per probed point, in
/// monitor px. `None`: not known (tilted, or a scale of zero), every sample stays.
fn travelled(mb: &MotionBlurSamples, scale: f64) -> Option<Vec<Vec<f64>>> {
    let all = &mb.transforms;
    if all.iter().any(ClipTransform::is_tilted) {
        return None;
    }
    // The points of the layer that are seen: a grid over the canvas, taken back into the layer by the middle sample. The
    // layer's own size is not needed (a corner outside the canvas shows nothing).
    let mid = &all[all.len() / 2];
    let m = Affine2::rot_scale(mid.rotation, mid.scale.x, mid.scale.y);
    let det = m.a * m.d - m.b * m.c;
    if det.abs() < 1e-9 {
        return None;
    }
    let (w, h) = (mb.format.display_width() as f64 / 2.0, mb.format.height as f64 / 2.0);
    let mut out = Vec::with_capacity(9);
    for y in [-h, 0.0, h] {
        for x in [-w, 0.0, w] {
            let q = Vec2::new(x, y) - mid.position;
            let local = Vec2::new((m.d * q.x - m.b * q.y) / det, (m.a * q.y - m.c * q.x) / det) + mid.anchor;
            let mut way = 0.0;
            let mut last = all[0].map(local);
            out.push(
                all.iter()
                    .map(|t| {
                        let p = t.map(local);
                        let d = p - last;
                        last = p;
                        way += (d.x * d.x + d.y * d.y).sqrt() * scale;
                        way
                    })
                    .collect(),
            );
        }
    }
    Some(out)
}

/// Where sample `k` of `n` lies among `total` samples, in the middle of its share: the index before it and the fraction to
/// the next one as `rest / (2 n)`.
fn place(k: usize, n: usize, total: usize) -> (usize, i64) {
    let c = (2 * k + 1) * total - n; // in 1 / (2 n), never negative: n <= total
    (c / (2 * n), (c % (2 * n)) as i64)
}

/// `mb` with `n` samples, each the one in the middle of its share (between two neighbors: their mix).
fn resampled(mb: &MotionBlurSamples, n: usize) -> MotionBlurSamples {
    let total = mb.transforms.len();
    if n == 0 || n >= total {
        return mb.clone();
    }
    let den = 2 * n as i64;
    let between = |k: usize| {
        let (i, rest) = place(k, n, total);
        (i, (i + 1).min(total - 1), rest)
    };
    let transforms = (0..n)
        .map(|k| {
            let (i, j, rest) = between(k);
            let (a, b, f) = (&mb.transforms[i], &mb.transforms[j], rest as f64 / den as f64);
            let mix = |a: f64, b: f64| a + (b - a) * f;
            let mix2 = |a: Vec2, b: Vec2| Vec2::new(mix(a.x, b.x), mix(a.y, b.y));
            let mut t = *a;
            t.position = mix2(a.position, b.position);
            t.scale = mix2(a.scale, b.scale);
            t.anchor = mix2(a.anchor, b.anchor);
            t.rotation = mix(a.rotation, b.rotation);
            t.tilt_x = mix(a.tilt_x, b.tilt_x);
            t.tilt_y = mix(a.tilt_y, b.tilt_y);
            t.opacity = mix(a.opacity, b.opacity);
            t
        })
        .collect();
    let local_times = if mb.local_times.len() == total {
        (0..n)
            .map(|k| {
                let (i, j, rest) = between(k);
                let (a, b) = (mb.local_times[i], mb.local_times[j]);
                a + Time::scaled_int(b - a, rest, den)
            })
            .collect()
    } else {
        Vec::new()
    };
    MotionBlurSamples { format: mb.format.clone(), transforms, local_times }
}

/// The number of samples to draw while playing. `scale`: monitor px per canvas px of the samples. `own_motion`: the layer
/// also moves by itself between the samples (a text animation), which the transforms do not tell. `per_sample`: every sample
/// renders passes of its own.
pub fn playback_sample_count(mb: &MotionBlurSamples, scale: f64, own_motion: bool, per_sample: bool) -> usize {
    let cap = MotionBlurSamples::PLAYBACK_MAX_SAMPLES;
    let total = mb.transforms.len();
    if total <= 2 || (total <= cap && own_motion) {
        return total;
    }
    let mean = |m: &MotionBlurSamples| m.transforms.iter().map(|t| t.opacity).sum::<f64>() / m.transforms.len() as f64;
    let whole = mean(mb);
    let ways = travelled(mb, scale);
    let fits = |n: usize, step: f64| {
        let Some(ways) = &ways else { return false };
        let along = |way: &[f64], k: usize| {
            let (i, rest) = place(k, n, total);
            way[i] + (way[(i + 1).min(total - 1)] - way[i]) * rest as f64 / (2 * n) as f64
        };
        (mean(&resampled(mb, n)) - whole).abs() <= OPACITY_STEP
            && ways.iter().all(|way| (1..n).all(|k| along(way, k) - along(way, k - 1) <= step))
    };
    let least = if own_motion { cap } else { 2 };
    let n = (least..total).find(|n| fits(*n, SMOOTH_STEP)).unwrap_or(total);
    if n > cap && (per_sample || fits(cap, CAPPED_STEP)) { cap } else { n }
}

/// A pass of `e` reads where the layer lies on the canvas, so the copies of a shutter cannot share it.
fn renders_per_sample(e: &ClipEffects) -> bool {
    e.segments.iter().any(|s| s.scope.iter().any(|m| m.source == MaskSource::Picture))
}

/// The requests of a frame that is shown while playing: the shutter samples of layers and nested clips thinned to what the
/// monitor can show (see the module). `view`: the monitor's pixels, the canvas is fitted into it; `None` = its own size.
/// Borrowed when nothing changes. Call it on the sequence-size requests, before the text pictures are drawn for them.
pub fn playback_requests<'a>(
    requests: &'a [LayerRequest],
    format: &SequenceFormat,
    view: Option<(u32, u32)>,
) -> Cow<'a, [LayerRequest]> {
    if !requests.iter().any(|r| r.motion_blur.is_some() || r.groups.iter().any(|g| g.motion_blur.is_some())) {
        return Cow::Borrowed(requests);
    }
    let fit = view.filter(|(w, h)| *w > 0 && *h > 0).map_or(1.0, |(w, h)| {
        (f64::from(w) / format.width.max(1) as f64).min(f64::from(h) / format.height.max(1) as f64)
    });
    let largest = |t: &ClipTransform| t.scale.x.abs().max(t.scale.y.abs());
    let mut out = requests.to_vec();
    let mut changed = false;
    let mut thin = |mb: &mut Option<MotionBlurSamples>, scale: f64, own_motion: bool, per_sample: bool| {
        let Some(m) = mb else { return };
        let n = playback_sample_count(m, scale, own_motion, per_sample);
        if n < m.transforms.len() {
            *m = resampled(m, n);
            changed = true;
        }
    };
    for r in &mut out {
        // Monitor px per canvas px of the level: a nested clip shown larger shows its inner motion larger.
        let mut scale = fit;
        for g in &mut r.groups {
            let shown =
                g.motion_blur.iter().flat_map(|m| &m.transforms).map(&largest).fold(largest(&g.transform), f64::max);
            thin(&mut g.motion_blur, scale, false, renders_per_sample(&g.effects));
            // The near side of a tilted picture is shown larger than its scale, by less than twice.
            scale *= if g.transform.is_tilted() { 2.0 * shown } else { shown };
        }
        let text = r.generator.as_ref().is_some_and(|g| g.kind == crate::sequence_conform::TEXT_KIND);
        thin(&mut r.motion_blur, scale, text, renders_per_sample(&r.effects));
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(requests) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect_transform_stage::EffectTransformStage;
    use crate::effects_evaluation::EffectSegment;
    use crate::evaluation::LayerGroup;
    use sq_core_masks::MaskShape;
    use sq_core_model::GeneratorRef;
    use sq_core_time::Id;

    fn format() -> SequenceFormat {
        SequenceFormat {
            width: 2160,
            height: 3840,
            frame_duration: Time::new(1, 30),
            audio_sample_rate: 48_000,
            pixel_aspect_store: None,
            unknown: sq_core_model::UnknownKeys::default(),
        }
    }

    /// A shutter of `angle` whose picture travels `way` px while it is open.
    fn moving(angle: f64, way: f64) -> MotionBlurSamples {
        let n = EffectTransformStage::sample_count(angle) as usize;
        let at = |k: usize| {
            let mut t = ClipTransform::IDENTITY;
            t.position = Vec2::new(way * k as f64 / (n - 1) as f64, 0.0);
            t
        };
        MotionBlurSamples { format: format(), transforms: (0..n).map(at).collect(), local_times: vec![] }
    }

    fn count(angle: f64, way: f64) -> usize {
        playback_sample_count(&moving(angle, way), 1.0, false, false)
    }

    #[test]
    fn slow_motion_needs_few_samples_and_fast_motion_keeps_all() {
        assert_eq!([0.5, 1.0, 3.0].map(|w| count(360.0, w)), [2, 3, 7]);
        assert_eq!(count(360.0, 7.0), 8, "8 samples up to 1 px apart");
        assert_eq!([10.0, 30.0, 400.0].map(|w| count(360.0, w)), [16, 16, 16], "8 would be separate images");
        assert_eq!([30.0, 400.0].map(|w| count(180.0, w)), [8, 8]);
        // Half the monitor size, half the way.
        assert_eq!(playback_sample_count(&moving(360.0, 2.0), 0.5, false, false), 3);
    }

    #[test]
    fn neighboring_samples_never_lie_farther_apart_than_the_rule_says() {
        for angle in [90.0, 180.0, 220.0, 360.0] {
            for tenth in 1..600 {
                let way = f64::from(tenth) / 10.0;
                let mb = moving(angle, way);
                let n = playback_sample_count(&mb, 1.0, false, false);
                let t = resampled(&mb, n).transforms;
                let step = t.windows(2).map(|p| p[1].position.x - p[0].position.x).fold(0.0, f64::max);
                let limit = if n == 8 { CAPPED_STEP } else { SMOOTH_STEP };
                assert!(n == mb.transforms.len() || step <= limit + 1e-9, "{angle} {way}: {n} samples, {step} px");
            }
        }
    }

    #[test]
    fn the_samples_left_keep_the_middle_and_the_times_of_the_blur() {
        let mut mb = moving(360.0, 15.0); // one px from sample to sample
        mb.local_times = (0..16).map(|k| Time::new(k, 16)).collect();
        let half = resampled(&mb, 8);
        let x: Vec<f64> = half.transforms.iter().map(|t| t.position.x).collect();
        assert_eq!(x, [0.5, 2.5, 4.5, 6.5, 8.5, 10.5, 12.5, 14.5]);
        assert_eq!(half.local_times[..2], [Time::new(1, 32), Time::new(5, 32)]);
        for n in 2..16 {
            let x: Vec<f64> = resampled(&mb, n).transforms.iter().map(|t| t.position.x).collect();
            assert!((x.iter().sum::<f64>() / n as f64 - 7.5).abs() < 1e-9, "{n} samples: {x:?}");
        }
    }

    #[test]
    fn rotation_scale_and_a_shake_count_as_way() {
        let with = |f: &dyn Fn(f64, &mut ClipTransform)| {
            let mut mb = moving(360.0, 0.0);
            let last = (mb.transforms.len() - 1) as f64;
            mb.transforms.iter_mut().enumerate().for_each(|(k, t)| f(k as f64 / last, t));
            playback_sample_count(&mb, 1.0, false, false)
        };
        assert_eq!(with(&|s, t| t.rotation = 3.0 * s), 16, "3 degrees move a corner by 115 px");
        assert_eq!(with(&|s, t| t.scale = Vec2::new(1.0 + 0.1 * s, 1.0 + 0.1 * s)), 16);
        // Out and back: the ends lie on each other, the way between does not.
        assert_eq!(with(&|s, t| t.position.y = 40.0 * (s * std::f64::consts::PI).sin()), 16);
        // A fade with no motion keeps its mean opacity.
        assert_eq!(with(&|s, t| t.opacity = s), 2);
        assert!(with(&|s, t| t.opacity = s * s * s * s) > 4);
        // Not known: every sample.
        assert_eq!(with(&|_, t| t.tilt_x = 10.0), 16);
        assert_eq!(with(&|_, t| t.scale = Vec2::ZERO), 16);
    }

    #[test]
    fn expensive_samples_and_text_keep_the_cap_of_8() {
        let fast = moving(360.0, 400.0);
        assert_eq!(playback_sample_count(&fast, 1.0, false, true), 8);
        // Text moves by itself: never under 8, more when its clip moves fast too.
        assert_eq!(playback_sample_count(&moving(360.0, 0.0), 1.0, true, false), 8);
        assert_eq!(playback_sample_count(&fast, 1.0, true, false), 16);
        assert_eq!(playback_sample_count(&moving(90.0, 0.0), 1.0, true, false), 4);
    }

    #[test]
    fn requests_and_their_nested_clips_are_thinned_for_the_monitor() {
        let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
        assert!(matches!(playback_requests(std::slice::from_ref(&r), &format(), None), Cow::Borrowed(_)));
        r.motion_blur = Some(moving(360.0, 1.0));
        let mut g = LayerGroup::new(Id::from_u128(5), Id::from_u128(6), Id::from_u128(7), format());
        g.transform.scale = Vec2::new(40.0, 40.0);
        g.motion_blur = Some(moving(220.0, 1.0));
        r.groups = vec![g];
        let one = [r.clone()];
        let counts = |view| {
            let out = playback_requests(&one, &format(), view);
            let n = |m: &Option<MotionBlurSamples>| m.as_ref().map_or(0, |m| m.transforms.len());
            (n(&out[0].groups[0].motion_blur), n(&out[0].motion_blur))
        };
        assert_eq!(counts(None), (3, 16), "shown 40 times larger the inner motion is fast");
        assert_eq!(counts(Some((108, 192))), (2, 5), "a monitor of a twentieth: 2 px of way, 0.4 px apart");
        let mut masked = r.clone();
        masked.groups.clear();
        masked.motion_blur = Some(moving(360.0, 400.0));
        let mut mask = MaskShape::new(Vec::new());
        mask.source = MaskSource::Picture;
        masked.effects.segments = vec![EffectSegment { scope: vec![mask], ..EffectSegment::default() }];
        let len = |r: &LayerRequest| {
            let out = playback_requests(std::slice::from_ref(r), &format(), None);
            out[0].motion_blur.as_ref().map_or(0, |m| m.transforms.len())
        };
        assert_eq!(len(&masked), 8);
        let mut text = r;
        text.groups.clear();
        text.motion_blur = Some(moving(360.0, 0.0));
        text.generator = Some(GeneratorRef {
            kind: crate::sequence_conform::TEXT_KIND.into(),
            payload: Vec::new(),
            payload_version: 1,
        });
        assert_eq!(len(&text), 8);
    }
}
