//! Several text clips that become one Graphic keep their picture: frames of the export's engine before and after.

use crate::export::render_still;
use sq_app_hosts::ExportSnapshot;
use sq_core_model::{ClipEffect, TrackKind};
use sq_core_time::{Id, IdSource as _, Keyframe, SequentialIds, Time, Vec2};
use sq_editor_session::EditorSession;
use sq_text::text_presets::{TextPresetApply, TextPresetCatalog};
use sq_text::text_style::TextStyle;
use sq_text::text_template::TextTemplate;

fn picture(s: &EditorSession, at: Time) -> Vec<u8> {
    let p = s.project();
    let snapshot =
        ExportSnapshot { timelines: p.timelines.clone(), media: p.media.clone(), use_proxies_for_export: false };
    let id = s.active_timeline().expect("sequence").id;
    render_still(&snapshot, id, at, Some(640)).expect("a frame").pixels
}

/// Three texts on V2 to V4 at different times over a full-frame shape on V1: one moves, one fades with a shadow, one has
/// an Intro and an Outro.
fn three_texts(s: &mut EditorSession) -> Vec<Id> {
    let fd = s.active_timeline().expect("sequence").frame_duration();
    while s.active_timeline().expect("sequence").tracks.iter().filter(|t| t.kind == TrackKind::Video).count() < 4 {
        s.add_track(TrackKind::Video);
    }
    let tracks: Vec<Id> = s
        .active_timeline()
        .expect("sequence")
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .map(|t| t.id)
        .collect();
    s.add_shape_clip(sq_core_model::ShapeKind::Rectangle, Some(Time::ZERO), Some(tracks[0]), Time::seconds(9));
    let mut clips = Vec::new();
    for (i, words) in ["First", "Second", "Third"].into_iter().enumerate() {
        let t = TextTemplate::new(words, words, TextStyle { size: 220.0, ..TextStyle::default() });
        let at = Time::seconds(i as i64 * 2);
        let id = s.add_text_clip(&t, Some(at), Some(tracks[i + 1]), Time::seconds(4), None, true).expect("text clip");
        if i == 2 {
            let set = TextPresetApply::apply_motion(&TextPresetCatalog::motions()[0], None);
            s.update_text_clip(id, &t, Some(&set), false);
        }
        clips.push(id);
    }
    let mut ids = SequentialIds::default();
    s.perform("Setup", None, |p| {
        for tr in p.timelines.iter_mut().flat_map(|t| t.tracks.iter_mut()) {
            for (i, id) in clips.iter().enumerate() {
                let Some(mut c) = tr.clip(*id).cloned() else { continue };
                c.animation.position.value = Vec2::new(-200.0 + 180.0 * i as f64, -240.0 + 200.0 * i as f64);
                if i == 0 {
                    let mut key = |f: i64, x: f64| Keyframe::new(ids.next_id(), fd * f, Vec2::new(x, -200.0));
                    c.animation.position.track.insert(key(0, -300.0));
                    c.animation.position.track.insert(key(80, 300.0));
                }
                if i == 1 {
                    c.animation.opacity.value = 0.6;
                    c.animation.rotation.value = 0.3;
                    c.effects.push(ClipEffect::make(ids.next_id(), ClipEffect::DROP_SHADOW_KIND).expect("shadow"));
                }
                tr.replace(c);
            }
        }
    });
    clips
}

#[test]
fn several_texts_become_one_graphic_with_the_same_picture() {
    if sq_gpu::gpu::Gpu::new().is_err() {
        sq_os::skip_test!("skipped: no graphics device");
    }
    let dir = std::env::temp_dir().join(format!("sq-make-graphic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp folder");
    let (mut s, _) = crate::untitled_session(&dir);
    let clips = three_texts(&mut s);
    let fd = s.active_timeline().expect("sequence").frame_duration();
    // Start, middle and last frame of every text, and a few frames into it (its Intro).
    let mut times: Vec<Time> = Vec::new();
    for id in &clips {
        let t = s.active_timeline().expect("sequence");
        let c = t.tracks.iter().find_map(|t| t.clip(*id)).expect("clip").timeline();
        times.extend([c.start, c.start + fd * 5, c.start + fd * 60, c.end() - fd]);
    }
    let before: Vec<Vec<u8>> = times.iter().map(|t| picture(&s, *t)).collect();
    assert!(before.iter().any(|p| p != &before[0]), "the texts change over time");
    s.select(clips.iter().copied().collect(), Default::default());
    let depth = s.undo_depth();
    assert!(s.make_graphic(), "{:?}", s.last_error());
    assert_eq!(s.undo_depth(), depth + 1, "one undo step");
    let all: Vec<_> = s.active_timeline().expect("sequence").tracks.iter().flat_map(|t| t.clips().to_vec()).collect();
    assert_eq!(all.len(), 2, "the shape and one Graphic");
    for (t, old) in times.iter().zip(&before) {
        let new = picture(&s, *t);
        let far = new.iter().zip(old).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert_eq!(far, 0, "the picture at {t:?} differs by up to {far}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
