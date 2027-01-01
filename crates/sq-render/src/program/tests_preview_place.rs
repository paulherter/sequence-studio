// SPDX-License-Identifier: GPL-3.0-or-later
//! The playing preview puts a clip exactly where the paused picture and the export do: each case is drawn at the sequence size,
//! brought down to the monitor, and compared with the preview drawn at the monitor's size.

use super::tests_work_size::{H, Scene, W, area, chain, frame_of, grade, noise, steady, vertical};
use super::{ProgramCompositor, WarpMap};
use crate::compositor::gpu_test_support::gpu;
use sq_core_effects::effects_evaluation::{ClipEffects, EffectMasks, EffectSegment, ImageFilter};
use sq_core_effects::evaluation::{LayerGroup, LayerHooks, LayerRequest, TimelineEvaluation};
use sq_core_effects::preview_scale::{scale_format, whole_factor};
use sq_core_masks::MaskShape;
use sq_core_model::{AnimatedProperty, Clip, Timeline, Track, TrackKind};
use sq_core_time::{Id, IdSource as _, Keyframe, KeyframeTrack, SequentialIds, Time, TimeRange, Vec2};
use std::sync::Arc;

/// Soft areas only: what differs between the two sizes is the place, not the resampling.
pub(super) fn soft_picture() -> sq_frame::sqframe::SQFrame {
    frame_of(|x, y| 0.6 * noise(x / 150.0, y / 150.0) + 0.4 * noise(x / 60.0 + 7.0, y / 60.0))
}

/// How far `b` lies from `a` in pixels, and how equal they are in dB, over the whole picture (one Lucas-Kanade step, green). Not beside the black outside a
/// layer: its hard edge falls on whole pixels at either size.
pub(super) fn shift(a: &[u8], b: &[u8], w: usize) -> (f64, f64, f64) {
    let g = |p: &[u8], i: usize| f64::from(p[i * 4 + 1]);
    let (mut xx, mut xy, mut yy, mut xt, mut yt) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut e, mut n) = (0.0, 0.0);
    for i in w..a.len() / 4 - w {
        let beside = |p: &[u8]| [i - 1, i, i + 1, i - w, i + w].iter().any(|n| g(p, *n) < 4.0);
        if i % w == 0 || i % w == w - 1 || beside(a) || beside(b) {
            continue;
        }
        let (dx, dy) = ((g(a, i + 1) - g(a, i - 1)) / 2.0, (g(a, i + w) - g(a, i - w)) / 2.0);
        let dt = g(a, i) - g(b, i);
        (e, n) = (e + dt * dt, n + 1.0);
        (xx, xy, yy) = (xx + dx * dx, xy + dx * dy, yy + dy * dy);
        (xt, yt) = (xt + dx * dt, yt + dy * dt);
    }
    assert!(n > 1000.0, "nothing to compare");
    let db = 10.0 * (255.0f64.powi(2) / (e / n).max(1e-6)).log10();
    let det = (xx * yy - xy * xy).max(1e-9);
    ((yy * xt - xy * yt) / det, (xx * yt - xy * xt) / det, db)
}

fn mask() -> MaskShape {
    let ellipse = (0..48).map(|n| (f64::from(n) / 48.0 * std::f64::consts::TAU).sin_cos());
    let mut m = MaskShape::new(ellipse.map(|(s, c)| Vec2::new(0.45 + 0.25 * c, 0.5 + 0.3 * s)).collect());
    (m.feather, m.expansion) = (90.0, 40.0);
    m
}

fn plain() -> LayerRequest {
    let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
    r.transform.scale = Vec2::new(0.6, 0.6);
    r
}

fn anchored() -> LayerRequest {
    let mut r = plain();
    r.transform.anchor = Vec2::new(260.0, -140.0);
    r.transform.position = Vec2::new(60.0, -45.0);
    r.transform.rotation = 20.0;
    r
}

/// A clip whose position, scale and anchor are keyframed over a second, evaluated at three instants.
fn keyframed() -> Vec<LayerRequest> {
    let second = TimeRange::new(Time::ZERO, Time::new(1, 1));
    let mut c = Clip::new(Id::from_u128(1), "c", Id::from_u128(2), TrackKind::Video, second, Time::ZERO);
    let mut ids = SequentialIds::default();
    let mut keys = |a: (f64, f64), b: (f64, f64)| {
        let k = [(Time::ZERO, a), (Time::new(24, 25), b)]
            .map(|(t, v)| Keyframe::new(ids.next_id(), t, Vec2::new(v.0, v.1)));
        AnimatedProperty { value: Vec2::new(a.0, a.1), track: KeyframeTrack::with_keys(k.to_vec()) }
    };
    c.animation.position = keys((0.0, 0.0), (80.0, -60.0));
    c.animation.scale = keys((0.45, 0.45), (0.9, 0.9));
    c.animation.anchor = keys((0.0, 0.0), (300.0, 120.0));
    let mut t = Track::new(Id::from_u128(9), TrackKind::Video);
    t.set_clips(vec![c]);
    let tl = Timeline::new(Id::from_u128(8), "t", vertical(), vec![t]);
    let layers = |f: i64| tl.video_layers(Time::new(f, 25), &|_| None, &LayerHooks::plain(), None);
    [3, 12, 21].into_iter().flat_map(layers).collect()
}

#[test]
fn the_preview_puts_a_clip_where_the_paused_picture_does() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let segment = |f: &dyn Fn(&mut EffectSegment)| {
        let mut s = EffectSegment::default();
        f(&mut s);
        ClipEffects { segments: vec![s], ..ClipEffects::default() }
    };
    let with = |mut r: LayerRequest, e: ClipEffects| {
        r.effects = e;
        r
    };
    let masked = || ClipEffects { masks: vec![mask()], ..ClipEffects::default() };
    let mut scoped = segment(&|s| {
        s.filter = Some(ImageFilter::DirectionalBlur { dx: 60.0, dy: 25.0 });
        s.scope = vec![mask()];
    });
    scoped.segments.push(EffectSegment::default());
    let cropped = segment(&|s| {
        s.masks = EffectMasks { corner_radius: 60.0, feather: 50.0, ..EffectMasks::NONE };
        s.masks.crop.left = 0.1;
    });
    let mut tilted = anchored();
    (tilted.transform.tilt_x, tilted.transform.tilt_y) = (25.0, -20.0);
    let mut nested = anchored();
    let mut g = LayerGroup::new(Id::from_u128(5), Id::from_u128(6), Id::from_u128(7), vertical());
    g.transform = anchored().transform;
    g.effects = masked();
    nested.groups.push(g);
    let mut cases: Vec<(String, LayerRequest)> = vec![
        ("plain".into(), plain()),
        ("anchor".into(), anchored()),
        ("soft mask".into(), with(plain(), masked())),
        ("anchor, soft mask".into(), with(anchored(), masked())),
        ("anchor, blur in a soft mask".into(), with(anchored(), scoped)),
        ("anchor, blur and shadow, soft mask".into(), {
            with(anchored(), ClipEffects { masks: vec![mask()], ..chain(12.0) })
        }),
        ("anchor, soft crop, round".into(), with(anchored(), cropped)),
        ("anchor, tilt".into(), tilted),
        ("nested, anchor, soft mask".into(), nested),
    ];
    cases.extend(keyframed().into_iter().enumerate().map(|(n, r)| (format!("keyframes {n}"), r)));
    let f = vertical();
    let mut wrong = Vec::new();
    for map in [None, Some(steady())] as [Option<Arc<WarpMap>>; 2] {
        let mut scene = Scene {
            pc: ProgramCompositor::new(&gpu).expect("compositor"),
            frame: soft_picture(),
            grade: grade(),
            map: map.clone(),
        };
        for (name, r) in &cases {
            let paused = scene.shoot(r, &f, false);
            for k in [0.3, 0.45, 0.62, 0.8].map(|k| whole_factor(&f, k)) {
                let small = scale_format(&f, k);
                let (w, h) = (small.width as usize, small.height as usize);
                let got = scene.shoot(&r.scaled(k).expect("scalable"), &small, true);
                let down = area(&paused, f.width as usize, f.height as usize, w, h);
                let (x, y, db) = shift(&down, &got, w);
                let line = format!(
                    "{name}, stabiliser {}, monitor {k:.3}: off by ({x:.2}, {y:.2}) px, {db:.1} dB",
                    map.is_some()
                );
                sq_os::errln!("PLACE {line}");
                if x.hypot(y) > 0.1 || db < 45.0 {
                    wrong.push(line);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} pictures differ:\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!((W, H), (1920, 1080));
}
