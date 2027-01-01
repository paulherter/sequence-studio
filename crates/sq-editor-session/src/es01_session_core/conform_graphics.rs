//! A Graphic (one clip, many texts and shapes) on a new frame size. Its items keep their arrangement: the group moves
//! with the frame, and shrinks as one when it would leave the title safe area, so lines never run into each other and no
//! text is cut off. An item as wide or as high as the old frame is a background: it covers the new frame the same way.

use sq_core_effects::sequence_conform::{ConformMode, SequenceConform};
use sq_core_graphics::graphics_editing::{GraphicsDocumentEditingExt as _, GraphicsRect, Vec2PropertyExt as _};
use sq_core_model::graphics_item_range::GraphicsTextTime;
use sq_core_model::{Clip, FollowTarget, GeneratorRef, GraphicsLayer, SequenceFormat, Timeline, TrackKind};
use sq_core_time::{Time, Vec2};
use sq_text::portable_text_carets::TextGeneratorBoxExt as _;
use sq_text::text_generator::TextGenerator;

/// Every Graphic of `t`, a sequence just taken from `old` to its own format.
pub(super) fn conform_graphics(t: &mut Timeline, old: &SequenceFormat) {
    let new = t.format.clone();
    if (old.display_width(), old.height) == (new.display_width(), new.height)
        || old.display_width() <= 0
        || old.height <= 0
    {
        return;
    }
    for track in t.tracks.iter_mut().filter(|t| t.kind == TrackKind::Video) {
        let changed: Vec<Clip> = track.clips().iter().filter_map(|c| conformed(c, old, &new)).collect();
        for c in changed {
            track.replace(c);
        }
    }
}

fn conformed(clip: &Clip, old: &SequenceFormat, new: &SequenceFormat) -> Option<Clip> {
    let mut doc = clip.graphics()?.clone();
    let (sx, sy) = (new.display_width() as f64 / old.display_width() as f64, new.height as f64 / old.height as f64);
    let measure = |g: &GeneratorRef, t: GraphicsTextTime| -> Option<GraphicsRect> {
        TextGenerator::portable_graphics_rect(g, t.local, t.duration.unwrap_or(clip.duration()), new)
    };
    // Where each item rests: the middle of the time it shows.
    let rests: Vec<(Time, GraphicsRect)> = doc
        .layers
        .iter()
        .map(|l| {
            let shown = doc.shown_range(l, clip.duration());
            let at = shown.start + Time::scaled_int(shown.duration, 1, 2);
            let p = l.animation.position.value_at_local(at);
            let point = GraphicsRect { min_x: p.x, min_y: p.y, max_x: p.x, max_y: p.y };
            (at, doc.bounds_of(l.id, at, Some(&measure)).unwrap_or(point))
        })
        .collect();
    let background =
        |r: &GraphicsRect| r.width() >= old.display_width() as f64 - 1.0 || r.height() >= old.height as f64 - 1.0;
    let group = rests.iter().map(|(_, r)| *r).filter(|r| !background(r)).reduce(|a, b| a.union(&b));

    // The group: `k` in size, its center moved to `to`.
    let safe = SequenceConform::safe_half_extent(new);
    let (from, to, k) = group.map_or((Vec2::ZERO, Vec2::ZERO, 1.0), |g| {
        let fit = |have: f64, room: f64| if have > room { room / have } else { 1.0 };
        let k = fit(g.width(), safe.x * 2.0).min(fit(g.height(), safe.y * 2.0));
        let hold = |c: f64, half: f64, room: f64| c.clamp(-(room - half).max(0.0), (room - half).max(0.0));
        let to = Vec2::new(
            hold(g.mid_x() * sx, g.width() * k / 2.0, safe.x),
            hold(g.mid_y() * sy, g.height() * k / 2.0, safe.y),
        );
        (Vec2::new(g.mid_x(), g.mid_y()), to, k)
    });
    let fill = SequenceConform::frame_factor(old, new, ConformMode::Fill);
    for (l, (at, r)) in doc.layers.iter_mut().zip(&rests) {
        if background(r) {
            place(l, *at, |p| Vec2::new(p.x * sx, p.y * sy), fill, (sx, sy));
        } else {
            place(l, *at, |p| Vec2::new(to.x + (p.x - from.x) * k, to.y + (p.y - from.y) * k), k, (sx, sy));
        }
        if let Some(f) = l.follow.as_mut().filter(|f| f.target != FollowTarget::Frame) {
            f.padding *= k;
        }
    }
    let mut out = SequenceConform::conform_text(clip, old, new, None);
    out.set_graphics(Some(doc));
    (out != *clip).then_some(out)
}

/// The item rests at `rest(where it rested)`, `k` times its size. A fly-in keeps its way: a key's distance from the rest
/// grows with a wider frame, so a start outside the picture stays outside.
fn place(l: &mut GraphicsLayer, at: Time, rest: impl Fn(Vec2) -> Vec2, k: f64, frame: (f64, f64)) {
    let a = &mut l.animation;
    let was = a.position.value_at_local(at);
    if a.position.is_animated() {
        let (kx, ky) = (k.max(frame.0), k.max(frame.1));
        let moved = SequenceConform::scaled(&a.position, kx, ky);
        a.position = moved.offset_by(rest(was) - Vec2::new(was.x * kx, was.y * ky));
    } else {
        a.position.value = rest(a.position.value);
    }
    if k != 1.0 {
        a.scale = SequenceConform::scaled(&a.scale, k, k);
    }
}
