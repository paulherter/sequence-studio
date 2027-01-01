//! What a click on the Program picture selects: the topmost visible thing under the pointer, whatever track is targeted.

use sq_core_time::{Id, Vec2};
use sq_draw_monitor::text_hit_test::TextHitTest;
use sq_editor_session::EditorSession;
use sq_inspector_ui::graphics::editor::GraphicsEditor;
use std::collections::BTreeSet;

/// The topmost thing at a point: a clip, or one layer of a Graphic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TopHit {
    pub clip: Id,
    /// The layer of the Graphic `clip`.
    pub layer: Option<Id>,
    /// Words that a double-click opens: a text clip or a text layer.
    pub is_text: bool,
}

/// The topmost visible, unlocked thing at sequence point `p` and the playhead.
pub(super) fn top_hit(session: &EditorSession, p: Vec2) -> Option<TopHit> {
    let tl = session.display_timeline()?;
    let variant = session.active_variant_id();
    let clip = TextHitTest::topmost_visual_clip(p, &tl, session.project(), session.playhead(), variant);
    let layer = GraphicsEditor::layer_hit(session, p);
    match (clip, layer) {
        (clip, Some(l)) if clip.is_none_or(|(track, _)| l.track_index >= track) => {
            Some(TopHit { clip: l.clip, layer: Some(l.layer), is_text: l.is_text })
        }
        (Some((track, id)), _) => {
            let clip = tl.tracks[track].clip(id)?;
            let is_text =
                clip.generator.as_ref().is_some_and(|g| g.kind == sq_text::text_generator::TextGenerator::KIND);
            Some(TopHit { clip: id, layer: None, is_text })
        }
        _ => None,
    }
}

/// `MonitorPanel::graphic_on_top`.
pub(super) fn graphic_on_top(session: &EditorSession, p: Vec2) -> Option<Id> {
    top_hit(session, p).filter(|h| h.is_text || h.layer.is_some()).map(|h| h.clip)
}

/// Select tool click on the Program picture: selects the topmost thing there, in a Graphic also its layer.
pub fn pick_clip(session: &mut EditorSession, editor: Option<&mut GraphicsEditor>, p: Vec2) {
    let Some(hit) = top_hit(session, p) else { return };
    match (hit.layer, editor) {
        (Some(layer), Some(editor)) => {
            session.select(BTreeSet::from([hit.clip]), BTreeSet::new());
            editor.sync(session);
            editor.select(session, BTreeSet::from([layer]));
        }
        (Some(_), None) => {}
        (None, _) => session.select(BTreeSet::from([hit.clip]), BTreeSet::new()),
    }
}
