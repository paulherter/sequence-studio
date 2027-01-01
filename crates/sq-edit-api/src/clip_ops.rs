//! Operations on clips, texts in time, captions and the In/Out range. Each is one serde case: the request keys are the
//! field names, unknown keys are refused, and every edit is the model's own (the one the gesture or the menu uses).

use crate::param_ops::{OpFailure, with_clip};
use crate::time_limits::WireTime;
use serde::{Deserialize, Deserializer, Serialize};
use sq_core_audio::timeline_caption_edits::TimelineCaptionEditsExt;
use sq_core_edit::source_edit_placement::SourceEditPlacementExt;
use sq_core_edit::timeline_magnetic_verbs::MagneticVerbsExt;
use sq_core_edit::timeline_replace_media::{ReplaceAlignment, ReplacementMedia, TimelineReplaceMediaExt};
use sq_core_graphics::graphics_editing::GraphicsDocumentEditingExt;
use sq_core_model::{CaptionItem, Clip, ClipEdge, EditError, GraphicsDocument, MediaRef, Timeline};
use sq_core_time::{Id, IdSource, Time, TimeRange};
use std::collections::BTreeSet;

/// The caption styles every project has; a saved look is known once something in the sequence uses it.
const STYLES: [&str; 3] = ["default", "outline", "pill"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Edge {
    Head,
    Tail,
}

impl From<Edge> for ClipEdge {
    fn from(e: Edge) -> ClipEdge {
        match e {
            Edge::Head => ClipEdge::Head,
            Edge::Tail => ClipEdge::Tail,
        }
    }
}

fn wire<'de, D: Deserializer<'de>>(d: D) -> Result<Time, D::Error> {
    WireTime::deserialize(d).map(|w| w.time)
}

fn wire_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Time>, D::Error> {
    Ok(Option::<WireTime>::deserialize(d)?.map(|w| w.time))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum ClipOp {
    /// The text (or shape) shows from `to` on, a time inside the graphic; its length stays.
    MoveTextLayer {
        clip: Id,
        layer: Id,
        #[serde(deserialize_with = "wire")]
        to: Time,
    },
    /// The text (or shape) starts (`head`) or ends (`tail`) at `to`, a time inside the graphic.
    TrimTextLayer {
        clip: Id,
        layer: Id,
        edge: Edge,
        #[serde(deserialize_with = "wire")]
        to: Time,
    },
    /// The layer goes to `index`, 0 = at the bottom.
    OrderTextLayer {
        clip: Id,
        layer: Id,
        index: usize,
    },
    /// Copies with everything on them, linked partners included: right after the clips, or at `at` like a paste.
    DuplicateClip {
        clips: Vec<Id>,
        #[serde(default, deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        at: Option<Time>,
    },
    /// The clip plays `media` from `sourceIn` (default its start); place, length, effects and keys stay.
    ReplaceClip {
        clip: Id,
        media: Id,
        #[serde(default, deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        source_in: Option<Time>,
    },
    /// Marks the range from `in` up to `out`; a mark left out stays as it is, `clear` takes the old ones away first.
    SetInOut {
        #[serde(default, rename = "in", deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        start: Option<Time>,
        #[serde(default, rename = "out", deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        end: Option<Time>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
    },
    /// Text and times of one caption (sequence times).
    SetCaption {
        caption: Id,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        from: Option<Time>,
        #[serde(default, deserialize_with = "wire_opt", skip_serializing_if = "Option::is_none")]
        to: Option<Time>,
    },
    SplitCaption {
        caption: Id,
        #[serde(deserialize_with = "wire")]
        at: Time,
    },
    MergeCaptions {
        captions: Vec<Id>,
    },
    RemoveCaptions {
        captions: Vec<Id>,
    },
    /// The style of a caption track (default: of every one).
    SetCaptionStyle {
        style: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<Id>,
    },
}

impl ClipOp {
    pub const NAMES: [&'static str; 11] = [
        "moveTextLayer",
        "trimTextLayer",
        "orderTextLayer",
        "duplicateClip",
        "replaceClip",
        "setInOut",
        "setCaption",
        "splitCaption",
        "mergeCaptions",
        "removeCaptions",
        "setCaptionStyle",
    ];

    pub fn name(&self) -> &'static str {
        let i = match self {
            Self::MoveTextLayer { .. } => 0,
            Self::TrimTextLayer { .. } => 1,
            Self::OrderTextLayer { .. } => 2,
            Self::DuplicateClip { .. } => 3,
            Self::ReplaceClip { .. } => 4,
            Self::SetInOut { .. } => 5,
            Self::SetCaption { .. } => 6,
            Self::SplitCaption { .. } => 7,
            Self::MergeCaptions { .. } => 8,
            Self::RemoveCaptions { .. } => 9,
            Self::SetCaptionStyle { .. } => 10,
        };
        Self::NAMES[i]
    }

    pub fn times(&self) -> Vec<Time> {
        match self {
            Self::MoveTextLayer { to, .. } | Self::TrimTextLayer { to, .. } => vec![*to],
            Self::SplitCaption { at, .. } => vec![*at],
            Self::DuplicateClip { at, .. } => at.iter().copied().collect(),
            Self::ReplaceClip { source_in, .. } => source_in.iter().copied().collect(),
            Self::SetInOut { start: a, end: b, .. } | Self::SetCaption { from: a, to: b, .. } => {
                a.iter().chain(b).copied().collect()
            }
            _ => vec![],
        }
    }

    /// Runs the operation on `t`; `media` is the project's item a `replaceClip` names.
    pub(crate) fn apply(
        &self,
        t: &mut Timeline,
        media: Option<&MediaRef>,
        ids: &mut dyn IdSource,
    ) -> Result<(), OpFailure> {
        let frame = t.frame_duration();
        match self {
            Self::MoveTextLayer { clip, layer, to } => {
                with_layer(t, *clip, *layer, |doc, d| doc.move_item_range(*layer, *to, d))
            }
            Self::TrimTextLayer { clip, layer, edge, to } => {
                with_layer(t, *clip, *layer, |doc, d| doc.trim_item_range(*layer, (*edge).into(), *to, d, frame))
            }
            Self::OrderTextLayer { clip, layer, index } => with_layer(t, *clip, *layer, |doc, _| {
                doc.move_to_index(&BTreeSet::from([*layer]), i64::try_from(*index).unwrap_or(i64::MAX));
            }),
            Self::DuplicateClip { clips, at } => duplicate(t, clips, *at, ids),
            Self::ReplaceClip { clip, source_in, .. } => {
                let m = media.and_then(replacement).ok_or("replaceClip: the media has no known length")?;
                let source_in = source_in.unwrap_or(Time::ZERO);
                Ok(t.replace_media(*clip, &m, ReplaceAlignment::ClipStart { source_in })?)
            }
            Self::SetInOut { start, end, clear } => set_in_out(t, *start, *end, *clear, frame),
            Self::SetCaption { caption, text, from, to } => {
                if text.is_none() && from.is_none() && to.is_none() {
                    return Err("setCaption: pass text, from or to".into());
                }
                if let Some(text) = text {
                    t.set_caption_text(*caption, text.split('\n').map(str::to_string).collect())?;
                }
                if from.is_some() || to.is_some() {
                    retime(t, *caption, *from, *to, frame)?;
                }
                Ok(())
            }
            Self::SplitCaption { caption, at } => {
                let (at, r) = (at.snapped(frame), caption_of(t, *caption)?.range);
                if at <= r.start || at >= r.end() {
                    return Err("splitCaption: `at` lies outside the caption".into());
                }
                t.split_caption(*caption, at, ids)?;
                Ok(())
            }
            Self::MergeCaptions { captions } => {
                if captions.len() < 2 {
                    return Err("mergeCaptions: pass two or more captions".into());
                }
                t.merge_captions(&captions.iter().copied().collect())?;
                Ok(())
            }
            Self::RemoveCaptions { captions } => {
                for c in captions {
                    t.delete_caption(*c)?;
                }
                Ok(())
            }
            Self::SetCaptionStyle { style, track } => set_style(t, style, *track),
        }
    }
}

fn with_layer(
    t: &mut Timeline,
    clip: Id,
    layer: Id,
    f: impl FnOnce(&mut GraphicsDocument, Time),
) -> Result<(), OpFailure> {
    with_clip(t, clip, |c: &mut Clip| {
        let d = c.duration();
        let doc = c.graphics_store.as_mut().ok_or("the clip is not a graphics clip")?;
        if doc.index_of(layer).is_none() {
            return Err(format!("no layer {layer} on this clip").into());
        }
        f(doc, d);
        Ok(())
    })
}

fn duplicate(t: &mut Timeline, clips: &[Id], at: Option<Time>, ids: &mut dyn IdSource) -> Result<(), OpFailure> {
    let named: Vec<&Clip> = t.tracks.iter().flat_map(|k| k.clips()).filter(|c| clips.contains(&c.id)).collect();
    if clips.is_empty() || clips.iter().any(|id| named.iter().all(|c| c.id != *id)) {
        return Err(EditError::ClipNotFound.into());
    }
    let links: BTreeSet<Id> = named.iter().filter_map(|c| c.link).collect();
    let all: BTreeSet<Id> = t
        .tracks
        .iter()
        .flat_map(|k| k.clips())
        .filter(|c| clips.contains(&c.id) || c.link.is_some_and(|l| links.contains(&l)))
        .map(|c| c.id)
        .collect();
    match at {
        None => t.magnetic_duplicate(&all, ids)?,
        Some(at) => {
            let copied = t.magnetic_clipboard(&all).ok_or(EditError::ClipNotFound)?;
            t.magnetic_paste(&copied, at, false, ids)?
        }
    };
    Ok(())
}

fn replacement(r: &MediaRef) -> Option<ReplacementMedia> {
    let info = r.info.as_ref();
    Some(ReplacementMedia {
        id: r.id,
        name: r.name.clone(),
        duration: info.map(|i| i.duration).or(r.duration)?,
        has_video: info.is_none_or(|i| i.video.is_some()),
        has_audio: info.is_some_and(|i| i.audio.is_some()),
        is_still: info.is_some_and(|i| i.is_still),
    })
}

fn set_in_out(
    t: &mut Timeline,
    start: Option<Time>,
    end: Option<Time>,
    clear: bool,
    frame: Time,
) -> Result<(), OpFailure> {
    if clear && start.is_none() && end.is_none() {
        t.set_marked_range(None);
        return Ok(());
    }
    if start.is_none() && end.is_none() {
        return Err("setInOut: pass in, out or clear: true".into());
    }
    if clear {
        t.set_marked_range(None);
    }
    let (had_in, had_out) = t.explicit_marks();
    let (a, b) = (start.or(had_in).map(|x| x.snapped(frame)), end.or(had_out).map(|x| x.snapped(frame)));
    match (a, b) {
        (Some(a), _) if a < Time::ZERO => Err("setInOut: in lies before the sequence".into()),
        (Some(a), Some(b)) if a >= b => Err("setInOut: out must come after in".into()),
        (Some(a), Some(b)) => {
            t.set_marked_range(Some(TimeRange::from_end(a, b)));
            Ok(())
        }
        (Some(a), None) => {
            t.mark_in_at(a);
            Ok(())
        }
        (None, Some(b)) if b < frame => Err("setInOut: out must come after the start".into()),
        // Mark Out names the last frame inside the range.
        (None, Some(b)) => {
            t.mark_out_at(b - frame);
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn caption_of(t: &Timeline, id: Id) -> Result<&CaptionItem, OpFailure> {
    let found = t.caption_tracks.iter().flat_map(|k| k.items()).find(|c| c.id == id);
    found.ok_or_else(|| format!("no caption {id} in this sequence").into())
}

/// A caption gives way to nobody: a neighbor in the way is an answer, not a shorter caption.
fn retime(t: &mut Timeline, id: Id, from: Option<Time>, to: Option<Time>, frame: Time) -> Result<(), OpFailure> {
    let old = caption_of(t, id)?.range;
    let (from, to) = (from.unwrap_or(old.start).snapped(frame), to.unwrap_or(old.end()).snapped(frame));
    if to <= from || from < Time::ZERO {
        return Err("setCaption: to must come after from, and from not before 0".into());
    }
    let length = (to - from).min(old.duration);
    t.trim_caption(id, ClipEdge::Tail, old.start + length)?;
    t.move_caption(id, from)?;
    t.trim_caption(id, ClipEdge::Tail, to)?;
    let got = caption_of(t, id)?.range;
    if (got.start, got.end()) != (from, to) {
        return Err("setCaption: another caption is in the way; move or trim that one first".into());
    }
    Ok(())
}

fn set_style(t: &mut Timeline, style: &str, track: Option<Id>) -> Result<(), OpFailure> {
    let used = t.caption_tracks.iter().any(|k| k.style_ref == style || k.items().iter().any(|i| i.style_ref == style));
    if !STYLES.contains(&style) && !used {
        return Err(format!(
            "setCaptionStyle: no style '{style}'; known: {} and the styles this sequence already uses",
            STYLES.join(", ")
        )
        .into());
    }
    let tracks: Vec<Id> =
        t.caption_tracks.iter().map(|k| k.id).filter(|id| track.is_none_or(|only| only == *id)).collect();
    if tracks.is_empty() {
        return Err("setCaptionStyle: no such caption track".into());
    }
    for id in tracks {
        t.set_caption_style(style, None, id, false)?;
    }
    Ok(())
}
