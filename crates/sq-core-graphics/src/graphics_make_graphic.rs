// SPDX-License-Identifier: GPL-3.0-or-later
// Swift: Graphics+MakeGraphic.swift
//
// Make Graphic (G9): a text / shape clip becomes a graphics clip with one layer. Several of them become one graphics clip
// with a layer each (`make_one_graphic`).

use sq_core_effects::effect_transform_stage::ClipStageEval;
use sq_core_effects::effects_evaluation::ClipEffectsEval as _;
use sq_core_model::project_media_ops::GeneratorPlacement;
use sq_core_model::{
    BlendMode, COLOR_KIND, Clip, ClipEffect, EditError, GeneratorRef, GraphicsContent, GraphicsDocument, GraphicsLayer,
    Project, Timeline, TrackKind,
};
use sq_core_time::{Id, IdSource, Time, TimeRange};
use std::collections::BTreeSet;

/// The text generator's kind (Swift `GeneratorRef.text`). `sq-core-effects` keeps a copied literal until it imports this.
pub const TEXT_KIND: &str = "text";

/// Clip queries of Make Graphic.
pub trait ClipMakeGraphicExt {
    /// A text or shape generator clip (can become a graphic).
    fn is_text_or_shape(&self) -> bool;
    /// The clip is rendered over a shutter (Motion shutter open or keyed, a Motion Blur effect or a transform-stage effect).
    fn has_motion_blur(&self) -> bool;
}

impl ClipMakeGraphicExt for Clip {
    fn is_text_or_shape(&self) -> bool {
        self.generator.as_ref().is_some_and(|g| g.kind == TEXT_KIND || g.shape_kind().is_some())
    }

    fn has_motion_blur(&self) -> bool {
        self.effects.iter().any(|e| e.enabled && (e.kind == ClipEffect::MOTION_BLUR_KIND || self.moves_clip(e)))
            || self.motion_enabled && self.animation.is_shutter_open_or_keyed()
    }
}

/// Why `c` as a layer of a Graphic starting at `start` would not look or behave as it does now (`None` = it does): a layer
/// has no clip-level grade, masks, blending with the tracks below, speed or links of its own.
fn layer_blocker(c: &Clip, start: Time) -> Option<&'static str> {
    if c.mask_store.as_ref().is_some_and(|m| !m.is_empty()) {
        return Some("Remove the masks first.");
    }
    if c.blend_mode != BlendMode::Normal {
        return Some("Set the blend mode to Normal first.");
    }
    if !(c.motion_enabled && c.opacity_enabled) {
        return Some("Turn Transform on first.");
    }
    if c.is_retimed() || c.hold_frame.is_some() {
        return Some("Reset the speed first.");
    }
    if c.zones.is_some() {
        return Some("Turn off \"Keep intro and outro when trimmed\" first.");
    }
    if c.link.is_some() {
        return Some("Unlink the clips first.");
    }
    if c.bundle.is_some() {
        return Some("Unbundle the clips first.");
    }
    if c.markers.as_ref().is_some_and(|m| !m.is_empty()) {
        return Some("Remove the clip markers first.");
    }
    if c.template_slots.as_ref().is_some_and(|s| !s.is_empty()) {
        return Some("Texts of a title template stay clips.");
    }
    let drops = |e: &ClipEffect| e.kind == COLOR_KIND || e.kind == ClipEffect::DATE_STAMP_KIND;
    if c.grade_link.is_some() || c.baked_store.is_some() || c.effects.iter().any(drops) {
        return Some("Remove the color effects first.");
    }
    // Effects that run on the clip's own clock (grain, noise) start over with the Graphic: compare what they do.
    let layer = as_layer(c, c.id, start);
    let mut host = Clip::new(c.id, &c.name, c.id, TrackKind::Video, TimeRange::new(Time::ZERO, c.duration()), start);
    host.source.duration = c.timeline().end() - start;
    let as_clip = host.graphics_layer_clip(&layer);
    let step = |n: i64| c.start + Time::new(c.duration().value() * n / 7, c.duration().timescale());
    let same = (0..7).map(step).all(|t| {
        let now = c.effects_at(t);
        now.temporal.is_none() && now == as_clip.effects_at(t)
    });
    (!same).then_some("Remove the effects that change over time first.")
}

/// Text or shape clip `c` as a layer `id` of a Graphic starting at `start`: same place, keys, effects and time.
fn as_layer(c: &Clip, id: Id, start: Time) -> GraphicsLayer {
    let content = match c.generator.as_ref().and_then(GeneratorRef::shape_kind) {
        Some(kind) => GraphicsContent::Shape { kind },
        None => GraphicsContent::Text { generator: c.generator.clone().unwrap_or_else(GeneratorRef::graphics_clip) },
    };
    let mut l = GraphicsLayer::new(id, &c.name, content);
    let shift = c.start - start;
    l.animation = c.animation.remapped(|t| t + shift);
    l.effects = c.effects.iter().map(|e| e.remapped(|t| t + shift)).collect();
    l.is_visible = c.is_enabled;
    l.label = c.label;
    l
}

/// Make Graphic on a sequence.
pub trait TimelineMakeGraphicExt {
    /// Several text and shape clips as one Graphic: the index of the track it goes on, or why it cannot be without changing
    /// the picture. Checked besides each clip itself: transitions on them, locked or hidden tracks, and other clips between
    /// them in the stack.
    fn one_graphic_track(&self, ids: &BTreeSet<Id>) -> Result<usize, &'static str>;
    /// `ProjectMakeGraphicExt::make_graphic_blocker` for clip `c` of this sequence.
    fn make_graphic_blocker(&self, c: &Clip) -> Option<&'static str>;
}

impl TimelineMakeGraphicExt for Timeline {
    fn one_graphic_track(&self, ids: &BTreeSet<Id>) -> Result<usize, &'static str> {
        let picked: Vec<(usize, &Clip)> = self
            .tracks
            .iter()
            .enumerate()
            .flat_map(|(i, t)| t.clips().iter().filter(|c| ids.contains(&c.id)).map(move |c| (i, c)))
            .collect();
        let (Some(start), Some(end)) =
            (picked.iter().map(|p| p.1.start).min(), picked.iter().map(|p| p.1.timeline().end()).max())
        else {
            return Err("Select a text or shape clip.");
        };
        for (i, c) in &picked {
            if let Some(why) = self.make_graphic_blocker(c).or_else(|| layer_blocker(c, start)) {
                return Err(why);
            }
            let t = &self.tracks[*i];
            if t.is_locked {
                return Err("Unlock the tracks first.");
            }
            if !t.is_visible {
                return Err("Show the tracks first.");
            }
            if t.transitions.iter().any(|x| x.outgoing == Some(c.id) || x.incoming == Some(c.id)) {
                return Err("Remove the transitions first.");
            }
        }
        if picked
            .iter()
            .any(|p| p.1.attachment.as_ref().map(|a| a.host) != picked[0].1.attachment.as_ref().map(|a| a.host))
        {
            return Err("These clips are attached to different clips.");
        }
        let from: BTreeSet<usize> = picked.iter().map(|p| p.0).collect();
        let read = |c: &Clip| c.mask_store.iter().flatten().filter_map(|m| m.picture_track).collect::<Vec<Id>>();
        let read: Vec<Id> = self.tracks.iter().flat_map(|t| t.clips()).flat_map(read).collect();
        if from.len() > 1 && from.iter().any(|i| read.contains(&self.tracks[*i].id)) {
            return Err("A mask uses the picture of one of these tracks.");
        }
        let whole = TimeRange::from_end(start, end);
        let others = |i: usize| self.tracks[i].clips().iter().filter(|c| !ids.contains(&c.id));
        // The topmost of their tracks that has room and where no clip changes sides with another one.
        let fits = |to: usize| {
            !others(to).any(|c| c.timeline().overlaps(&whole))
                && picked.iter().all(|(i, p)| {
                    (to.min(*i) + 1..to.max(*i))
                        .filter(|k| self.tracks[*k].kind == TrackKind::Video && self.tracks[*k].is_visible)
                        .all(|k| !others(k).any(|c| c.is_enabled && c.timeline().overlaps(&p.timeline())))
                })
        };
        from.into_iter().rev().find(|i| fits(*i)).ok_or("Another clip lies between these clips.")
    }

    fn make_graphic_blocker(&self, c: &Clip) -> Option<&'static str> {
        if !c.is_text_or_shape() {
            return Some("Only text and shape clips can become graphics.");
        }
        if c.variant_store.as_ref().is_some_and(|s| !s.items.is_empty())
            || (c.generator.as_ref().is_some_and(|g| g.kind == TEXT_KIND) && !self.variants.is_empty())
        {
            return Some("Remove format variants first.");
        }
        if c.has_motion_blur() {
            return Some("Turn off motion blur first.");
        }
        if let Some(e) = c.effects.iter().find(|e| e.kind == ClipEffect::SHAPE_EFFECT_KIND)
            && (e.parameters.values().any(|p| p.is_animated()) || e.colors.values().any(|p| p.is_animated()))
        {
            return Some("Remove the keys of the shape first.");
        }
        None
    }
}

/// Make Graphic on a project.
pub trait ProjectMakeGraphicExt {
    /// Why `clip_id` cannot become a graphic without changing its picture or behavior; `None` when it can. Hints are shown to
    /// the user. Refused: format variants (their conform and per-effect overrides only reach text / clip-level effects),
    /// motion blur (graphic layers are not sampled over the shutter) and a keyed Shape effect (keys on layer effects do not
    /// follow trims and animation zones yet).
    fn make_graphic_blocker(&self, clip_id: Id) -> Option<&'static str>;
    /// True when `clip_id` is a text or shape clip that can become a graphic (`make_graphic_blocker` is `None`).
    fn can_convert_to_graphics(&self, clip_id: Id) -> bool;
    /// Turns a text or shape clip into a graphics clip with one layer at identity, so evaluation draws the same picture: the
    /// text payload is copied unchanged; a shape's kind and Shape effect move to the layer. The clip keeps its Motion, other
    /// effects, masks, blend mode, zones and markers (they now apply to the graphic as a whole). One mutation = one undo
    /// step. `ClipNotFound` for an unknown clip or one that is not text or shape, `TrackLocked` on a locked track.
    fn convert_to_graphics(&mut self, clip_id: Id, ids: &mut dyn IdSource) -> Result<GraphicsLayer, EditError>;
    /// Turns the text and shape clips `clips` of sequence `timeline` into one Graphic with a layer each, stacked as their
    /// tracks were and shown when they were. Refused as `NotConvertible` when `one_graphic_track` says why. Returns the
    /// Graphic.
    fn make_one_graphic(&mut self, timeline: Id, clips: &BTreeSet<Id>, ids: &mut dyn IdSource)
    -> Result<Id, EditError>;
}

impl ProjectMakeGraphicExt for Project {
    fn make_graphic_blocker(&self, clip_id: Id) -> Option<&'static str> {
        for t in &self.timelines {
            if let Some(c) = t.tracks.iter().find_map(|tr| tr.clip(clip_id)) {
                return t.make_graphic_blocker(c);
            }
        }
        Some("Select a text or shape clip.")
    }

    fn can_convert_to_graphics(&self, clip_id: Id) -> bool {
        self.make_graphic_blocker(clip_id).is_none()
    }

    fn convert_to_graphics(&mut self, clip_id: Id, ids: &mut dyn IdSource) -> Result<GraphicsLayer, EditError> {
        for ti in 0..self.timelines.len() {
            for tr in 0..self.timelines[ti].tracks.len() {
                let Some(mut c) = self.timelines[ti].tracks[tr].clip(clip_id).cloned() else { continue };
                let Some(r) = c.generator.clone().filter(|_| c.is_text_or_shape()) else {
                    return Err(EditError::ClipNotFound);
                };
                if self.timelines[ti].tracks[tr].is_locked {
                    return Err(EditError::TrackLocked);
                }
                if self.make_graphic_blocker(clip_id).is_some() {
                    return Err(EditError::NotConvertible);
                }
                let layer = if let Some(kind) = r.shape_kind() {
                    let mut effects = Vec::new();
                    if let Some(i) = c.effects.iter().position(|e| e.kind == ClipEffect::SHAPE_EFFECT_KIND) {
                        effects.push(c.effects.remove(i));
                    }
                    let mut l = GraphicsLayer::new(ids.next_id(), kind.title(), GraphicsContent::Shape { kind });
                    l.effects = effects;
                    l
                } else {
                    GraphicsLayer::text(ids.next_id(), r, "Text")
                };
                c.generator = Some(GeneratorRef::graphics_clip());
                c.set_graphics(Some(GraphicsDocument { layers: vec![layer.clone()], groups: Vec::new() }));
                self.timelines[ti].tracks[tr].replace(c);
                return Ok(layer);
            }
        }
        Err(EditError::ClipNotFound)
    }

    fn make_one_graphic(
        &mut self,
        timeline: Id,
        clips: &BTreeSet<Id>,
        ids: &mut dyn IdSource,
    ) -> Result<Id, EditError> {
        let mut made = None;
        self.edit(timeline, |t| {
            let to = t.one_graphic_track(clips).map_err(|_| EditError::NotConvertible)?;
            // Bottom track first: the order of the layers.
            let picked: Vec<Clip> =
                t.tracks.iter().flat_map(|t| t.clips()).filter(|c| clips.contains(&c.id)).cloned().collect();
            let first = picked.iter().min_by_key(|c| c.start).ok_or(EditError::ClipNotFound)?;
            let end = picked.iter().map(|c| c.timeline().end()).max().unwrap_or(first.start);
            let whole = TimeRange::from_end(first.start, end);
            let layers = picked.iter().map(|c| {
                let mut l = as_layer(c, ids.next_id(), whole.start);
                let shown = TimeRange::new(c.start - whole.start, c.duration());
                l.range = (c.timeline() != whole).then_some(shown);
                l
            });
            let layers = layers.collect();
            for track in &mut t.tracks {
                for id in clips {
                    track.remove(*id);
                }
            }
            let at =
                GeneratorPlacement { timeline, track: t.tracks[to].id, start: whole.start, duration: whole.duration };
            let id = t.place_generator_clip(GeneratorRef::graphics_clip(), Some("Graphic"), at, ids)?;
            let mut g = t.tracks[to].clip(id).cloned().ok_or(EditError::ClipNotFound)?;
            g.attachment.clone_from(&first.attachment);
            g.set_graphics(Some(GraphicsDocument { layers, groups: Vec::new() }));
            t.tracks[to].replace(g);
            made = Some(id);
            Ok(())
        })?;
        made.ok_or(EditError::ClipNotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics_create::test_support::{project, s};
    use crate::graphics_editing::ProjectGraphicsExt as _;
    use crate::shape_generator::ProjectShapeExt as _;
    use sq_core_model::project_media_ops::GeneratorPlacement;
    use sq_core_model::{AnimatedProperty, BlendMode, ClipAnimation, FormatVariant, ShapeKind, TrackKind};
    use sq_core_time::{Keyframe, SequentialIds, Time};

    fn setup() -> (Project, Id, Id, SequentialIds) {
        let mut ids = SequentialIds::default();
        let (p, tl, tr) = project(&[TrackKind::Video, TrackKind::Video, TrackKind::Audio], &mut ids);
        (p, tl, tr[1], ids)
    }

    fn at(tl: Id, track: Id, start: i64, dur: i64) -> GeneratorPlacement {
        GeneratorPlacement { timeline: tl, track, start: s(start), duration: s(dur) }
    }

    fn clip(p: &Project, id: Id) -> Clip {
        p.timelines[0].tracks.iter().find_map(|t| t.clip(id)).cloned().unwrap()
    }

    fn put(p: &mut Project, tl: Id, c: Clip) {
        p.edit(tl, |t| {
            for tr in &mut t.tracks {
                if tr.clip(c.id).is_some() {
                    tr.replace(c);
                    return Ok(());
                }
            }
            Err(EditError::ClipNotFound)
        })
        .unwrap();
    }

    /// Two shapes on V1 and V2 (0..4 and 2..6) of a three-track sequence.
    fn two_shapes() -> (Project, Id, [Id; 3], [Id; 2], SequentialIds) {
        let mut ids = SequentialIds::default();
        let (mut p, tl, tr) = project(&[TrackKind::Video, TrackKind::Video, TrackKind::Video], &mut ids);
        let a = p.add_shape_clip(ShapeKind::Rectangle, at(tl, tr[0], 0, 4), &mut ids).unwrap();
        let b = p.add_shape_clip(ShapeKind::Ellipse, at(tl, tr[1], 2, 4), &mut ids).unwrap();
        (p, tl, [tr[0], tr[1], tr[2]], [a, b], ids)
    }

    #[test]
    fn two_clips_become_one_graphic_that_keeps_their_order_and_times() {
        let (mut p, tl, _, [a, b], mut ids) = two_shapes();
        let mut c = clip(&p, b);
        c.animation.position.track.insert(Keyframe::new(ids.next_id(), s(1), sq_core_time::Vec2::new(5.0, 0.0)));
        put(&mut p, tl, c);
        let id = p.make_one_graphic(tl, &[a, b].into(), &mut ids).unwrap();
        let t = &p.timelines[0];
        assert_eq!(t.tracks.iter().map(|t| t.clips().len()).sum::<usize>(), 1);
        let g = clip(&p, id);
        assert_eq!(g.timeline(), TimeRange::new(s(0), s(6)));
        let d = g.graphics().unwrap();
        assert_eq!(
            d.layers.iter().map(|l| l.range).collect::<Vec<_>>(),
            [Some(TimeRange::new(s(0), s(4))), Some(TimeRange::new(s(2), s(4)))]
        );
        assert_eq!(d.layers[1].animation.position.track.keys[0].time, s(3), "the key stays on its frame");
    }

    /// Whatever a layer cannot keep is refused with a reason, and nothing changes.
    #[test]
    fn what_a_layer_cannot_keep_is_refused_with_a_reason() {
        let refused = |why: &str, change: &dyn Fn(&mut Clip, &mut SequentialIds)| {
            let (mut p, tl, _, [a, b], mut ids) = two_shapes();
            let mut c = clip(&p, b);
            change(&mut c, &mut ids);
            put(&mut p, tl, c);
            let before = p.clone();
            assert_eq!(p.timelines[0].one_graphic_track(&[a, b].into()), Err(why));
            assert_eq!(p.make_one_graphic(tl, &[a, b].into(), &mut ids), Err(EditError::NotConvertible));
            assert_eq!(p, before);
        };
        refused("Set the blend mode to Normal first.", &|c, _| c.blend_mode = BlendMode::Screen);
        refused("Turn Transform on first.", &|c, _| c.motion_enabled = false);
        refused("Unlink the clips first.", &|c, ids| c.link = Some(ids.next_id()));
        refused("Turn off motion blur first.", &|c, _| {
            c.animation.shutter_angle = AnimatedProperty::new(180.0);
        });
        // A grain runs on the clip's clock: it would show other frames of itself.
        refused("Remove the effects that change over time first.", &|c, ids| {
            c.effects.push(ClipEffect::make(ids.next_id(), ClipEffect::TRACKING_NOISE_KIND).unwrap());
        });
    }

    #[test]
    fn another_clip_between_them_in_the_stack_is_refused() {
        let (mut p, tl, tr, [a, b], mut ids) = two_shapes();
        let c = p.add_shape_clip(ShapeKind::Line, at(tl, tr[2], 0, 1), &mut ids).unwrap();
        assert_eq!(
            p.timelines[0].one_graphic_track(&[a, c].into()),
            Ok(0),
            "on V1 neither changes sides with V2's clip"
        );
        p.add_shape_clip(ShapeKind::Line, at(tl, tr[1], 0, 1), &mut ids).unwrap();
        assert_eq!(p.timelines[0].one_graphic_track(&[a, c].into()), Err("Another clip lies between these clips."));
        assert_eq!(p.timelines[0].one_graphic_track(&[a, b].into()), Ok(0), "V2 has no room left, V1 has");
        p.timelines[0].tracks[1].is_locked = true;
        assert_eq!(p.timelines[0].one_graphic_track(&[a, b].into()), Err("Unlock the tracks first."));
    }

    #[test]
    fn shape_clip_keeps_picture_and_clip_properties() {
        let (mut p, tl, v2, mut ids) = setup();
        let id = p.add_shape_clip(ShapeKind::Ellipse, at(tl, v2, 1, 4), &mut ids).unwrap();
        let mut c = clip(&p, id);
        c.animation.position = AnimatedProperty::new(sq_core_time::Vec2::new(40.0, -20.0));
        c.blend_mode = BlendMode::Multiply;
        let blur = ClipEffect::make(ids.next_id(), ClipEffect::GAUSSIAN_BLUR_KIND).unwrap();
        c.effects.push(blur);
        put(&mut p, tl, c.clone());
        let style_before = clip(&p, id).shape_style(Time::ZERO);
        p.convert_to_graphics(id, &mut ids).unwrap();
        let n = clip(&p, id);
        assert!(n.is_graphics() && n.graphics().unwrap().layers.len() == 1);
        assert!(n.animation == c.animation && n.blend_mode == BlendMode::Multiply && n.timeline() == c.timeline());
        assert!(n.effects.iter().any(|e| e.kind == ClipEffect::GAUSSIAN_BLUR_KIND));
        assert!(!n.effects.iter().any(|e| e.kind == ClipEffect::SHAPE_EFFECT_KIND));
        let l = &n.graphics().unwrap().layers[0];
        assert!(l.animation == ClipAnimation::default() && l.shape_effect().is_some());
        assert_eq!(l.shape_style(Time::ZERO), style_before);
        assert_eq!(l.name, "Ellipse");
    }

    #[test]
    fn text_clip_copies_the_payload_unchanged() {
        let (mut p, tl, v2, mut ids) = setup();
        let g = GeneratorRef { kind: "text".to_string(), payload: b"hello".to_vec(), payload_version: 3 };
        let id = p.add_generator_clip(g.clone(), Some("Title"), at(tl, v2, 0, 3), &mut ids).unwrap();
        p.convert_to_graphics(id, &mut ids).unwrap();
        let layer = clip(&p, id).graphics().unwrap().layers[0].clone();
        assert_eq!(layer.content, GraphicsContent::Text { generator: g });
    }

    #[test]
    fn refuses_what_would_change_the_picture() {
        let (mut p, tl, v2, mut ids) = setup();
        let keyed = p.add_shape_clip(ShapeKind::Rectangle, at(tl, v2, 0, 2), &mut ids).unwrap();
        let mut c = clip(&p, keyed);
        let key = Keyframe::new(ids.next_id(), Time::ZERO, 50.0);
        let e = c.effects.iter_mut().find(|e| e.kind == ClipEffect::SHAPE_EFFECT_KIND).unwrap();
        e.parameters.get_mut(ClipEffect::SHAPE_WIDTH_KEY).unwrap().track.insert(key);
        put(&mut p, tl, c);
        assert_eq!(p.make_graphic_blocker(keyed), Some("Remove the keys of the shape first."));
        assert_eq!(p.convert_to_graphics(keyed, &mut ids).unwrap_err(), EditError::NotConvertible);
        let blur = p.add_shape_clip(ShapeKind::Rectangle, at(tl, v2, 3, 2), &mut ids).unwrap();
        let mut m = clip(&p, blur);
        m.animation.shutter_angle = AnimatedProperty::new(180.0);
        put(&mut p, tl, m);
        assert_eq!(p.make_graphic_blocker(blur), Some("Turn off motion blur first."));
        let text = p
            .add_generator_clip(
                GeneratorRef { kind: "text".to_string(), payload: b"t".to_vec(), payload_version: 1 },
                None,
                at(tl, v2, 9, 1),
                &mut ids,
            )
            .unwrap();
        assert_eq!(p.make_graphic_blocker(text), None);
        p.timelines[0].variants = vec![FormatVariant {
            id: ids.next_id(),
            name: "V".to_string(),
            width: 1080,
            height: 1920,
            conform: sq_core_model::ConformMode::Fill,
        }];
        assert_eq!(p.make_graphic_blocker(text), Some("Remove format variants first."));
    }

    #[test]
    fn rejects_other_clips_and_locked_tracks() {
        let (mut p, tl, v2, mut ids) = setup();
        let g = p.add_graphics_clip(at(tl, v2, 0, 2), Vec::new(), &mut ids).unwrap();
        assert!(!p.can_convert_to_graphics(g));
        assert_eq!(p.make_graphic_blocker(g), Some("Only text and shape clips can become graphics."));
        assert_eq!(p.make_graphic_blocker(Id::from_u128(999)), Some("Select a text or shape clip."));
        assert_eq!(p.convert_to_graphics(g, &mut ids).unwrap_err(), EditError::ClipNotFound);
        assert_eq!(p.convert_to_graphics(Id::from_u128(999), &mut ids).unwrap_err(), EditError::ClipNotFound);
        let sh = p.add_shape_clip(ShapeKind::Rectangle, at(tl, v2, 5, 2), &mut ids).unwrap();
        assert!(p.can_convert_to_graphics(sh));
        p.timelines[0].tracks[1].is_locked = true;
        assert_eq!(p.convert_to_graphics(sh, &mut ids).unwrap_err(), EditError::TrackLocked);
    }
}
