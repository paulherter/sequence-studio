// SPDX-License-Identifier: GPL-3.0-or-later
//! Check M2: a title with a per-character In animation and an Out fade (the shape of the real project's "4.032" title:
//! blurred shadow, blur In per character with stagger, fade Out per line) is played twice through the app's own layer
//! path (`video_layers` -> `LayerRasters::layer`). The second pass must not draw a single picture again: every frame's
//! pixels are the very buffer the first pass drew. Drawn again, each of those frames costs a CPU text draw (shadow
//! blur + per-glyph blur) inside the composite, on every pass.

use super::handle::RasterProvider;
use super::layer_rasters::LayerRasters;
use super::testkit::{clip, id, timeline};
use sq_core_effects::evaluation::{LayerHooks, TimelineEvaluation};
use sq_core_model::anchored_animation::{AnimationAnchor, AnimationSet, KeyframeTemplate, TextAnimator};
use sq_core_model::{GeneratorRef, SequenceFormat, Timeline};
use sq_core_time::Time;
use sq_text::text_generator::TextGenerator;
use sq_text::text_style::{RGBAColor, TextShadow, TextStyle};
use sq_text::text_template::TextTemplate;
use std::path::Path;
use std::sync::Arc;

const CLIP_SECONDS: i64 = 2;

fn side(json: &str, seconds: (i64, i64), anchor: AnimationAnchor) -> KeyframeTemplate {
    let animator: TextAnimator = serde_json::from_str(json).expect("animator");
    let mut t = KeyframeTemplate::none();
    t.duration = Time::new(seconds.0, seconds.1);
    t.anchor = anchor;
    t.text_animator = Some(animator);
    t
}

pub(super) fn animated_title(text: &str) -> GeneratorRef {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Packages/SQText/Sources/SQText/Resources/Fonts");
    sq_text::portable_font_match::set_fonts_root(&root);
    let style = TextStyle {
        size: 48.0,
        shadow: Some(TextShadow::new(RGBAColor::BLACK, 2.0, 3.0, 12.0)),
        ..TextStyle::default()
    };
    let animation_in = side(
        r#"{"effect":"blur","unit":"character","duration":{"value":2,"timescale":5},"stagger":{"value":28,"timescale":1000}}"#,
        (2, 5),
        AnimationAnchor::Start,
    );
    let animation_out = side(
        r#"{"effect":"fade","unit":"line","duration":{"value":3,"timescale":25},"stagger":{"value":0,"timescale":1}}"#,
        (3, 25),
        AnimationAnchor::End,
    );
    let set = AnimationSet::new(Some(animation_in), Some(animation_out));
    TextGenerator::make_ref(&TextTemplate::new("t", text, style), Some(&set)).expect("ref")
}

pub(super) fn title_timeline(text: &str) -> Timeline {
    let mut c = clip(10, id(100), 0, 0, CLIP_SECONDS);
    c.generator = Some(animated_title(text));
    let mut tl = timeline(vec![vec![c]]);
    tl.format = SequenceFormat { width: 640, height: 360, ..tl.format };
    tl
}

/// One pass over every frame of the clip: the pixel buffer of each frame's title picture.
pub(super) fn play_once(rasters: &LayerRasters, tl: &Timeline) -> Vec<Arc<Vec<f32>>> {
    let fd = tl.frame_duration();
    (0i64..)
        .take_while(|n| fd * *n < Time::seconds(CLIP_SECONDS))
        .map(|n| {
            let requests = tl.video_layers(fd * n, &|_| None, &LayerHooks::plain(), None);
            let mut l = requests.into_iter().find(|l| l.generator.is_some()).expect("the title layer");
            l.clip_duration = Some(Time::seconds(CLIP_SECONDS));
            rasters.layer(&l, &tl.format).expect("a picture").pixels
        })
        .collect()
}

#[test]
fn an_animated_title_played_twice_draws_each_frame_once() {
    let tl = title_timeline("4.032");
    let rasters = LayerRasters::new();
    let first = play_once(&rasters, &tl);
    let distinct = first.windows(2).filter(|w| !Arc::ptr_eq(&w[0], &w[1])).count() + 1;
    assert!(distinct >= 10, "the title must animate over several frames, got {distinct} pictures");
    let second = play_once(&rasters, &tl);
    let redrawn: Vec<usize> =
        first.iter().zip(&second).enumerate().filter(|(_, (a, b))| !Arc::ptr_eq(a, b)).map(|(n, _)| n).collect();
    assert!(
        redrawn.is_empty(),
        "second pass drew {} of {} frames again on the CPU (frames {redrawn:?})",
        redrawn.len(),
        first.len()
    );
}
