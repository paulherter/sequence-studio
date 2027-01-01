// SPDX-License-Identifier: GPL-3.0-or-later
//! The shutter (motion blur): a moving layer or nested clip is rendered once and drawn once per sample. GPU tests skip with
//! a note when there is no adapter.

use super::hooks::ClipEffectHooks;
use crate::color::ToneMapping;
use crate::color::pipeline::{ColorOp, ColorPipeline};
use crate::compositor::gpu_test_support::{f16_to_f32, gpu};
use crate::compositor::{
    CompositorError, Content, Draw, EffectHooks, GpuCompositor, Picture, PictureSource, RenderLayer, RenderNode,
};
use sq_core_color::{FilmLook, GateWeave};
use sq_core_effects::effect_transform_stage::{EffectTransformStage, MotionBlurSamples};
use sq_core_effects::effects_evaluation::{ClipEffects, DropShadow, EffectMasks, EffectSegment};
use sq_core_effects::evaluation::{LayerGroup, LayerRequest};
use sq_core_effects::playback_blur::playback_requests;
use sq_core_masks::MaskShape;
use sq_core_model::{
    BasicCorrection, BlendMode, ClipTransform, ColorSpaceID, GeneratorRef, MaskSource, SequenceFormat, VideoTrackInfo,
};
use sq_core_time::{Id, Time, Vec2};
use sq_frame::sqframe::{SQFrame, SQFrameColorSpace, SQFramePixelFormat, SQFrameStorage};
use sq_gpu::gpu::{Gpu, GpuCommands};
use sq_gpu::layout::PixelFormat;
use std::sync::Arc;

struct Slot;
impl SQFrameStorage for Slot {}

/// A picture with fine detail (a 1 px checker, ramps, a hard edge), so any resampling shows.
fn picture(gpu: &Gpu, w: u32, h: u32) -> Picture {
    let t = gpu.texture(w, h, PixelFormat::Rgba8Unorm);
    let bytes: Vec<u8> = (0..h)
        .flat_map(|y| {
            (0..w).flat_map(move |x| {
                let c = if (x + y) % 2 == 0 { 40 } else { 0 };
                let edge = if (x / 37 + y / 23) % 2 == 0 { 120 } else { 20 };
                [(x * 200 / w) as u8 + c, edge + c, (y * 200 / h) as u8 + c, 255]
            })
        })
        .collect();
    gpu.upload_texture(&t, &bytes, w * 4);
    Picture::rgba(t, 1)
}

fn hint(w: i64, h: i64) -> VideoTrackInfo {
    VideoTrackInfo {
        width: w,
        height: h,
        codec: "ref".into(),
        bit_depth: 8,
        chroma: "4:4:4".into(),
        nominal_frame_duration: Time::new(1, 30),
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

fn canvas(w: i64, h: i64) -> SequenceFormat {
    SequenceFormat {
        width: w,
        height: h,
        frame_duration: Time::new(1, 30),
        audio_sample_rate: 48_000,
        pixel_aspect_store: None,
        unknown: sq_core_model::UnknownKeys::default(),
    }
}

fn clip(w: i64, h: i64) -> RenderLayer {
    let f = SQFrame::new(
        w as usize,
        h as usize,
        SQFramePixelFormat::Rgba8,
        SQFrameColorSpace::Unspecified,
        Time::ZERO,
        Arc::new(Slot),
    );
    let mut l = RenderLayer::new(Content::Frame { frame: f, color_hint: hint(w, h) });
    l.native_size = Some((w, h));
    l
}

fn grade() -> Arc<ColorPipeline> {
    let basic = BasicCorrection { exposure: 0.5, saturation: 150.0, contrast: 25.0, ..BasicCorrection::default() };
    Arc::new(ColorPipeline::new(
        ColorSpaceID::Rec709,
        vec![ColorOp::Conversion(None), ColorOp::Basic(basic)],
        ToneMapping::default(),
    ))
}

/// The samples of a shutter of `angle` degrees on a layer that moves `travel` px per frame, grows and turns a little.
fn samples(angle: f64, format: &SequenceFormat, base: ClipTransform, travel: f64) -> MotionBlurSamples {
    let n = EffectTransformStage::sample_count(angle);
    let transforms = (0..n)
        .map(|k| {
            let s = (k as f64 / (n - 1) as f64 - 0.5) * angle / 360.0;
            let mut t = base;
            t.position = base.position + Vec2::new(travel * s, travel * 0.4 * s);
            t.scale = Vec2::new(base.scale.x * (1.0 + 0.05 * s), base.scale.y * (1.0 + 0.05 * s));
            t.rotation = base.rotation + 3.0 * s;
            t
        })
        .collect();
    MotionBlurSamples { format: format.clone(), transforms, local_times: vec![] }
}

/// The same tree without sharing: separate copies, and hooks that finish every copy on their own.
struct Unshared(Arc<ClipEffectHooks>);

impl EffectHooks for Unshared {
    fn begin_render(&self) {
        self.0.begin_render();
    }

    fn finish_layer(
        &self,
        c: &mut GpuCompositor,
        draw: Draw,
        layer: &RenderLayer,
        format: &SequenceFormat,
        cmds: &mut GpuCommands,
        draws: &mut Vec<Draw>,
    ) -> Result<(), CompositorError> {
        self.0.finish_layer(c, draw, layer, format, cmds, draws)
    }

    fn encode_picture_mattes(
        &self,
        c: &mut GpuCompositor,
        nodes: &[RenderNode],
        format: &SequenceFormat,
        cmds: &mut GpuCommands,
        pictures: PictureSource,
    ) -> Result<bool, CompositorError> {
        self.0.encode_picture_mattes(c, nodes, format, cmds, pictures)
    }
}

/// Renders `nodes` shared and as separate copies and compares every half-float bit. Returns the grades of both.
fn assert_bit_equal(gpu: &Arc<Gpu>, name: &str, nodes: &[RenderNode], f: &SequenceFormat, p: &Picture) {
    let mut comp = ClipEffectHooks::compositor(gpu).expect("compositor");
    let shared = render(gpu, &mut comp, nodes, f, p);
    let grades = comp.grades();
    let images = comp.offscreens();
    let mut old = GpuCompositor::with_hooks(gpu, Arc::new(Unshared(ClipEffectHooks::new(gpu)))).expect("compositor");
    let copies: Vec<RenderNode> = nodes.iter().map(RenderNode::copies).collect();
    let separate = render(gpu, &mut old, &copies, f, p);
    let hash = shared.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3));
    let differing = shared.iter().zip(&separate).filter(|(a, b)| a != b).count();
    sq_os::errln!(
        "BLUR {name}: hash {hash:016x} differing bytes {differing}, grades {} -> {grades}, intermediates {} -> {images}",
        old.grades(),
        old.offscreens()
    );
    assert!(
        shared.as_chunks::<8>().0.iter().any(|px| px[..6] != shared[..6]),
        "{name}: an empty picture proves nothing"
    );
    assert_eq!(differing, 0, "{name}: the shared copies differ from separate ones");
}

fn request(n: u128) -> LayerRequest {
    LayerRequest::new(Id::from_u128(n), Id::from_u128(100 + n), Id::from_u128(200), Time::ZERO)
}

fn shadow() -> ClipEffects {
    let s = DropShadow {
        color: [0.1, 0.0, 0.2],
        opacity: 0.8,
        dx: 9.0,
        dy: 12.0,
        sigma: 6.0,
        spread: 0.1,
        shadow_only: false,
    };
    let round = EffectMasks { corner_radius: 24.0, ..EffectMasks::NONE };
    ClipEffects::new(
        vec![EffectSegment { masks: round, shadow: Some(s), ..EffectSegment::default() }, EffectSegment::default()],
        Vec::new(),
        Default::default(),
    )
}

/// The half-float bytes of `nodes` over black.
fn render(gpu: &Arc<Gpu>, comp: &mut GpuCompositor, nodes: &[RenderNode], f: &SequenceFormat, p: &Picture) -> Vec<u8> {
    let target = gpu.texture(f.width as u32, f.height as u32, PixelFormat::Rgba16Float);
    let mut cmds = gpu.commands();
    let lookup = |fr: &SQFrame| fr.storage_as::<Slot>().map(|_| p.clone());
    comp.render(nodes, f, &target, &mut cmds, false, &lookup).expect("render");
    gpu.submit_and_wait(cmds).expect("submit");
    gpu.read_texture(&target).expect("read")
}

#[test]
fn a_moving_graded_4k_clip_is_graded_once_per_frame() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let mut comp = ClipEffectHooks::compositor(&gpu).expect("compositor");
    let f = canvas(2160, 3840);
    let p = picture(&gpu, 3840, 2160);
    let mut l = clip(3840, 2160);
    l.color_pipeline = Some(grade());
    let mut r = request(1);
    r.motion_blur = Some(samples(180.0, &f, ClipTransform::IDENTITY, 120.0));
    render(&gpu, &mut comp, &RenderNode::tree(&[r], &[l]), &f, &p);
    sq_os::errln!("BLUR 4K 180: grades {} intermediates {}", comp.grades(), comp.offscreens());
    assert_eq!(comp.grades(), 1, "grade passes per frame");
}

/// "Combined 01": a nested clip with a shadow, 220 degrees, two children.
#[test]
fn a_moving_nested_clip_renders_its_children_once_per_frame() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let mut comp = ClipEffectHooks::compositor(&gpu).expect("compositor");
    let f = canvas(540, 960);
    let p = picture(&gpu, 480, 270);
    let mut g = LayerGroup::new(Id::from_u128(50), Id::from_u128(200), Id::from_u128(300), f.clone());
    g.effects = shadow();
    g.motion_blur = Some(samples(220.0, &f, g.transform, 60.0));
    let mut l = clip(480, 270);
    l.color_pipeline = Some(grade());
    let requests: Vec<LayerRequest> = (1..=2)
        .map(|n| {
            let mut r = request(n);
            r.groups = vec![g.clone()];
            r
        })
        .collect();
    render(&gpu, &mut comp, &RenderNode::tree(&requests, &[l.clone(), l]), &f, &p);
    sq_os::errln!("BLUR group 220: group images {} grades {}", comp.group_images(), comp.grades());
    assert_eq!((comp.group_images(), comp.grades()), (1, 2), "group images, grades of its two children");
}

/// A leaf layer with `angle` degrees of shutter from `base`, as the tree the app builds.
fn blurred(mut l: RenderLayer, angle: f64, f: &SequenceFormat, base: ClipTransform, travel: f64) -> Vec<RenderNode> {
    let mut r = request(1);
    r.transform = base;
    l.transform = base;
    r.motion_blur = Some(samples(angle, f, base, travel));
    RenderNode::tree(&[r], &[l])
}

fn at(scale: f64, rotation: f64) -> ClipTransform {
    let mut t = ClipTransform::IDENTITY;
    t.scale = Vec2::new(scale, scale);
    t.rotation = rotation;
    t.position = Vec2::new(11.3, -7.7);
    t
}

/// Paused picture and export: the shared picture gives the very bits of separate copies.
#[test]
fn shared_copies_are_bit_equal_to_separate_ones() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let f = canvas(540, 960);
    let p = picture(&gpu, 1920, 1080);
    let mut graded = clip(1920, 1080);
    graded.color_pipeline = Some(grade());
    let mut shadowed = graded.clone();
    shadowed.effects = shadow();
    let mut child = clip(1920, 1080);
    child.transform = at(0.25, 0.0);
    child.color_pipeline = Some(grade());
    for angle in [90.0, 180.0, 220.0, 360.0] {
        let case = |name: &str, nodes: &[RenderNode]| {
            assert_bit_equal(&gpu, &format!("{angle:.0} {name}"), nodes, &f, &p);
        };
        case("graded clip", &blurred(graded.clone(), angle, &f, at(0.4, 0.0), 90.0));
        case("ungraded clip, turned", &blurred(clip(1920, 1080), angle, &f, at(0.9, 12.0), 90.0));
        case("shadow and rounded corners", &blurred(shadowed.clone(), angle, &f, at(0.3, 4.0), 90.0));
        case("shadow, scale passes 50 %", &blurred(shadowed.clone(), angle, &f, at(0.5, 0.0), 90.0));

        let mut g = LayerGroup::new(Id::from_u128(50), Id::from_u128(200), Id::from_u128(300), f.clone());
        g.effects = shadow();
        g.transform = at(0.8, 5.0);
        g.transform.opacity = 0.9;
        g.motion_blur = Some(samples(angle, &f, g.transform, 70.0));
        let mut inside = request(2);
        // The nested child moves with a shutter of its own.
        inside.transform = child.transform;
        inside.motion_blur = Some(samples(angle, &f, child.transform, 30.0));
        let requests = [request(1), inside].map(|mut r| {
            r.groups = vec![g.clone()];
            r
        });
        case("group with shadow", &RenderNode::tree(&requests, &[child.clone(), child.clone()]));
        g.blend_mode = BlendMode::Screen;
        g.effects = ClipEffects::none();
        let requests = requests.map(|mut r| {
            r.groups = vec![g.clone()];
            r
        });
        let mut back = request(9);
        back.transform = at(1.0, 0.0);
        let layers = [clip(1920, 1080), child.clone(), child.clone()];
        case("group, Screen over a clip", &RenderNode::tree(&[&[back], &requests[..]].concat(), &layers));

        // Text: a linear premultiplied raster whose animation gives each sample its own placement.
        let title = SQFrame::new(
            1920,
            1080,
            SQFramePixelFormat::Rgba8,
            SQFrameColorSpace::Unspecified,
            Time::ZERO,
            Arc::new(Slot),
        );
        for (name, effects) in [("text", ClipEffects::none()), ("text with shadow", shadow())] {
            let mut text =
                RenderLayer::new(Content::LinearPremultiplied { frame: title.clone(), width: 400.0, height: 225.0 });
            text.effects = effects;
            text.sample_transforms = samples(angle, &f, at(1.1, -3.0), 40.0).transforms;
            case(name, &blurred(text, angle, &f, at(1.0, 0.0), 0.0));
        }
    }
}

/// The effects that read the placement, or run after it: they keep their own passes or are placed exactly.
#[test]
fn effects_that_know_the_placement_stay_bit_equal() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let f = canvas(540, 960);
    let p = picture(&gpu, 1920, 1080);
    let mut graded = clip(1920, 1080);
    graded.color_pipeline = Some(grade());
    let square =
        |a: f64, b: f64| MaskShape::new([(a, a), (b, a), (b, b), (a, b)].map(|(x, y)| Vec2::new(x, y)).to_vec());
    let blur = |scope: Vec<MaskShape>| {
        vec![EffectSegment { blur_after: 5.0, scope, ..EffectSegment::default() }, EffectSegment::default()]
    };
    let weave = GateWeave { offset_x: 3.0, offset_y: -2.0, rotation: 0.4, max_offset: 4.0, max_rotation: 0.5 };
    let lines = sq_core_color::Scanlines { intensity: 0.6, spacing: 6.0, thickness: 0.4 };
    let look = FilmLook { weave: Some(weave), scanlines: Some(lines), ..FilmLook::default() };
    let mut tilted = at(0.4, 6.0);
    tilted.tilt_x = 25.0;
    tilted.tilt_y = -15.0;
    let mut soft = shadow();
    soft.anti_flicker = 0.7;
    let all: Vec<(&str, ClipEffects, ClipTransform)> = vec![
        ("tilt, shadow", shadow(), tilted),
        ("tilt, plain", ClipEffects::none(), tilted),
        ("anti-flicker, shadow", soft, at(0.4, 6.0)),
        ("film look, weave, clip mask", ClipEffects::new(blur(vec![]), vec![square(0.2, 0.7)], look), at(0.4, 6.0)),
        ("film look, tilt", ClipEffects::new(blur(vec![]), Vec::new(), look), tilted),
        ("masked blur", ClipEffects::new(blur(vec![square(0.3, 0.8)]), Vec::new(), FilmLook::default()), at(0.4, 6.0)),
    ];
    for (name, effects, base) in all {
        let mut l = graded.clone();
        l.effects = effects;
        assert_bit_equal(&gpu, name, &blurred(l, 220.0, &f, base, 80.0), &f, &p);
    }

    // A Picture mask lies on the canvas: the blur it limits moves over the layer, every copy keeps its own chain.
    let track = Id::from_u128(777);
    let mut mask = MaskShape::new(Vec::new());
    mask.source = MaskSource::Picture;
    mask.picture_track = Some(track);
    let mut reader = request(1);
    reader.effects = ClipEffects::new(blur(vec![mask.clone()]), Vec::new(), FilmLook::default());
    reader.transform = at(0.4, 0.0);
    reader.motion_blur = Some(samples(220.0, &f, reader.transform, 80.0));
    let mut l = graded.clone();
    l.effects = reader.effects.clone();
    l.transform = reader.transform;
    let mut matte = request(2);
    matte.matte_for = Some(track);
    let mut shape = RenderLayer::new(Content::Solid { red: 1.0, green: 1.0, blue: 1.0 });
    shape.transform = at(0.3, 20.0);
    let nodes = RenderNode::tree(&[matte.clone(), reader.clone()], &[shape.clone(), l.clone()]);
    assert_bit_equal(&gpu, "blur limited by a Picture mask", &nodes, &f, &p);
    // As a clip mask it only cuts the last draw: one chain, a mask per copy.
    reader.effects = ClipEffects::new(blur(vec![]), vec![mask], FilmLook::default());
    l.effects = reader.effects.clone();
    assert_bit_equal(&gpu, "Picture clip mask", &RenderNode::tree(&[matte, reader], &[shape, l]), &f, &p);

    // An adjustment layer's effects run once too.
    let mut adjust = request(3);
    adjust.generator = Some(GeneratorRef { kind: "adjustment".into(), payload: Vec::new(), payload_version: 1 });
    adjust.effects = shadow();
    adjust.motion_blur = Some(samples(220.0, &f, ClipTransform::IDENTITY, 50.0));
    let layers = [graded, RenderLayer::adjustment(ClipTransform::IDENTITY, Some(grade()))];
    assert_bit_equal(&gpu, "adjustment layer", &RenderNode::tree(&[request(1), adjust], &layers), &f, &p);
}

/// Largest and mean difference of two pictures as display-encoded 8 bit values.
fn difference(a: &[u8], b: &[u8]) -> (f32, f32) {
    let encoded = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        255.0 * if v < 0.018 { 4.5 * v } else { 1.099 * v.powf(0.45) - 0.099 }
    };
    let px = |b: &[u8]| -> Vec<f32> {
        b.as_chunks::<2>().0.iter().map(|c| encoded(f16_to_f32(u16::from_le_bytes(*c)))).collect()
    };
    let d: Vec<f32> = px(a).iter().zip(&px(b)).map(|(a, b)| (a - b).abs()).collect();
    (d.iter().fold(0.0, |m, v| m.max(*v)), d.iter().sum::<f32>() / d.len() as f32)
}

/// Playing only, at monitor size: what the shared grade size of a growing layer and the bounded sample count change.
#[test]
fn the_playing_picture_stays_close_to_all_samples() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let f = canvas(540, 960);
    let p = picture(&gpu, 1920, 1080);
    let mut l = clip(1920, 1080);
    l.color_pipeline = Some(grade());
    let mut comp = ClipEffectHooks::compositor(&gpu).expect("compositor");
    let mut old = GpuCompositor::with_hooks(&gpu, Arc::new(Unshared(ClipEffectHooks::new(&gpu)))).expect("compositor");
    comp.preview_reduce = true;
    old.preview_reduce = true;
    for (angle, travel) in [(180.0, 90.0), (360.0, 90.0)] {
        let nodes = blurred(l.clone(), angle, &f, at(0.3, 0.0), travel);
        let copies: Vec<RenderNode> = nodes.iter().map(RenderNode::copies).collect();
        let shared = render(&gpu, &mut comp, &nodes, &f, &p);
        let separate = render(&gpu, &mut old, &copies, &f, &p);
        let (max, mean) = difference(&shared, &separate);
        sq_os::errln!(
            "BLUR playing, shared grade size, {angle}: grades {} -> {}, max {max:.2} mean {mean:.4}",
            old.grades(),
            comp.grades()
        );
        assert_eq!(comp.grades(), 1);
        assert!(max <= 24.0 && mean <= 1.0, "{angle}: max {max}, mean {mean}");
    }
    // The rows and columns well inside the clip (576 x 324, centered). Its unrounded border snaps to whole pixels, so the
    // outermost pixel of the blur holds one copy more or less (1/16 of the brightness) whatever the count: printed only.
    let inside = |b: &[u8]| -> Vec<u8> {
        (360..590).flat_map(|y| b[(y * 540 + 20) * 8..(y * 540 + 520) * 8].iter().copied()).collect()
    };
    let mut worst = 0.0f32;
    for (angle, travel) in [
        (180.0, 4.0),
        (180.0, 7.0),
        (220.0, 6.0),
        (220.0, 12.0),
        (360.0, 1.0),
        (360.0, 3.0),
        (360.0, 7.0),
        (360.0, 60.0),
    ] {
        let mut mb = samples(angle, &f, at(0.3, 0.0), travel);
        for t in &mut mb.transforms {
            (t.scale, t.rotation) = (Vec2::new(0.3, 0.3), 0.0);
        }
        let mut r = request(1);
        r.transform = at(0.3, 0.0);
        l.transform = r.transform;
        r.motion_blur = Some(mb.clone());
        let thin = playback_requests(std::slice::from_ref(&r), &f, None);
        let n = thin[0].motion_blur.as_ref().map_or(0, |m| m.transforms.len());
        let played = render(&gpu, &mut comp, &RenderNode::tree(&thin, std::slice::from_ref(&l)), &f, &p);
        let all = render(&gpu, &mut comp, &RenderNode::tree(&[r], std::slice::from_ref(&l)), &f, &p);
        let (max, mean) = difference(&inside(&played), &inside(&all));
        sq_os::errln!(
            "BLUR playing, {angle} deg, {travel} px/frame: {} -> {n} samples, inside max {max:.1} mean {mean:.2}, border max {:.1}",
            mb.transforms.len(),
            difference(&played, &all).0
        );
        worst = worst.max(max);
    }
    assert!(worst <= 12.0, "largest difference {worst} of 255");
}
