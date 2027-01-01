// Swift: TextHitTest.swift
//! Type tool: which text layer lies under a click in the Program monitor.

use sq_core_effects::adjustment_clip::ClipAdjustmentExt;
use sq_core_graphics::graphics_make_graphic::TEXT_KIND;
use sq_core_model::{Project, Timeline, Track, TrackKind};
use sq_core_time::{Id, Time, Vec2};
use sq_editor_session::es02_timeline_ops::{LayerBounds, OverlayTarget};
use sq_uikit::controls_grid::CGPoint;

/// Which layer lies under a click in the Program monitor. Pure (no session, no undo step): a click on existing text edits
/// it instead of making a second text.
pub enum TextHitTest {}

impl TextHitTest {
    /// Topmost visible text clip under `time` whose drawn rectangle contains `p` (sequence px from the canvas center);
    /// the last video track is the topmost, hidden tracks never hit.
    pub fn topmost_text_clip(p: Vec2, timeline: &Timeline, project: &Project, time: Time) -> Option<Id> {
        for track in timeline.tracks.iter().filter(|t| t.kind == TrackKind::Video && t.is_visible).rev() {
            for c in track.clips() {
                let Some(r) = &c.generator else { continue };
                if r.kind != TEXT_KIND {
                    continue;
                }
                let Some(o) = OverlayTarget::make(c, project, timeline, time, None) else { continue };
                if LayerBounds::rect(o.size, &o.display_transform()).contains(CGPoint::new(p.x, p.y)) {
                    return Some(c.id);
                }
            }
        }
        None
    }

    /// Topmost visible picture or text clip under `time` whose drawn rectangle contains `p`, with the index of its track (a
    /// click in the Program monitor selects it). The last video track is the topmost; which track is targeted plays no part.
    /// Audio, hidden and locked tracks never hit, nor an adjustment layer (it has no picture of its own).
    pub fn topmost_visual_clip(
        p: Vec2,
        timeline: &Timeline,
        project: &Project,
        time: Time,
        variant: Option<Id>,
    ) -> Option<(usize, Id)> {
        let usable = |t: &Track| t.kind == TrackKind::Video && t.is_visible && !t.is_locked;
        timeline.tracks.iter().enumerate().rev().filter(|(_, t)| usable(t)).find_map(|(index, track)| {
            // A graphics clip is picked through its layers (Graphics overlay), not as a canvas-sized box.
            let mut clips = track.clips().iter().filter(|c| c.is_enabled && !c.is_graphics() && !c.is_adjustment());
            let hit = clips.find(|c| {
                OverlayTarget::make(c, project, timeline, time, variant)
                    .is_some_and(|o| LayerBounds::rect(o.size, &o.display_transform()).contains(CGPoint::new(p.x, p.y)))
            })?;
            Some((index, hit.id))
        })
    }
}
