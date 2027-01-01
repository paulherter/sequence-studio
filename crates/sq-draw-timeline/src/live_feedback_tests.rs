//! What the hand sees while it works on the timeline: the clip layer is cached, so every gesture that changes the picture
//! has to show up in the next frame, and the answer to the pointer (hover, press) is never kept in the cached layer.

use crate::panel_tests::Rig;
use crate::panel_tests::bands::{setup, target};
use sq_draw::{Canvas, Color, DrawQuad, DrawTheme, InputEvent};
use sq_timeline_ui::{OpacityLine, VolumeLine};
use sq_uikit::controls_grid::CGRect;
use sq_uikit::redesign_tokens::color;

/// One frame as the window draws it, through the clip layer's cache.
fn frame(r: &mut Rig) -> Vec<DrawQuad> {
    let mut cv = Canvas::with_size(1000.0, 400.0, None, 1.0);
    r.p.draw_timeline(&mut cv);
    cv.list.quads().to_vec()
}

fn quads_of(quads: &[DrawQuad], c: Color) -> usize {
    quads.iter().filter(|q| q.color == c).count()
}

fn hover(r: &mut Rig, x: f64, y: f64) {
    r.send(InputEvent::MouseMoved { x: x as f32, y: y as f32 });
}

/// A point on the clip away from its lines and edges.
fn body(rect: &CGRect) -> (f64, f64) {
    (rect.mid_x().round(), (rect.max_y() - 4.0).round())
}

#[test]
fn the_hover_ring_follows_the_pointer_in_the_next_frame() {
    let mut r = setup();
    let ring = DrawTheme::default().token(color::CLIP_HOVER);
    let (_, rect) = target(&r, 0);
    let (x, y) = body(&rect);
    hover(&mut r, 5000.0, 5000.0);
    assert_eq!(quads_of(&frame(&mut r), ring), 0, "no pointer, no ring");
    hover(&mut r, x, y);
    assert!(quads_of(&frame(&mut r), ring) > 0, "the clip under the pointer has no ring");
    hover(&mut r, 5000.0, 5000.0);
    assert_eq!(quads_of(&frame(&mut r), ring), 0, "the ring stayed behind");
}

#[test]
fn a_pressed_clip_darkens_at_once_and_only_while_it_is_held() {
    let mut r = setup();
    let veil = DrawTheme::default().token(color::CLIP_PRESSED);
    let (_, rect) = target(&r, 0);
    let (x, y) = body(&rect);
    for press in ["not selected yet", "already selected"] {
        hover(&mut r, x, y);
        assert_eq!(quads_of(&frame(&mut r), veil), 0, "{press}: dark before the press");
        r.p.last_click = None; // a new press, not a double-click
        r.down(x, y);
        assert!(quads_of(&frame(&mut r), veil) > 0, "{press}: the press does not show");
        r.up(x, y);
        assert_eq!(quads_of(&frame(&mut r), veil), 0, "{press}: dark after the release");
    }
}

#[test]
fn the_pressed_veil_moves_with_the_dragged_clip() {
    let mut r = setup();
    let veil = DrawTheme::default().token(color::CLIP_PRESSED);
    let (_, rect) = target(&r, 0);
    let (x, y) = body(&rect);
    hover(&mut r, x, y);
    r.down(x, y);
    let at = |q: &[DrawQuad]| q.iter().find(|q| q.color == veil).map(|q| q.rect.x);
    let before = at(&frame(&mut r)).expect("veil");
    r.drag(x + 60.0, y);
    r.drag(x + 260.0, y);
    let after = at(&frame(&mut r)).expect("the dragged clip lost its veil");
    assert!(after - before > 200.0, "the veil stayed at {after} (was {before})");
}

#[test]
fn a_line_drag_shows_every_step() {
    for (track, lane_y) in [(1, None), (0, Some(0.5))] {
        let mut r = setup();
        let (mut c, rect) = target(&r, track);
        let y = match lane_y {
            None => VolumeLine::y_for_db(0.0, &VolumeLine::lane(&rect)).round(),
            Some(opacity) => {
                c.animation.opacity.value = opacity;
                r.s.replace_clip(&c, "Opacity", false);
                r.sync();
                OpacityLine::y_for_opacity(opacity, &OpacityLine::lane(&rect)).round()
            }
        };
        let x = rect.mid_x().round();
        r.down(x, y);
        assert!(matches!(r.p.gesture, Some(crate::panel::Gesture::Band(_))), "the line missed the press");
        r.drag(x, y + 4.0);
        let first = frame(&mut r);
        r.drag(x, y + 8.0);
        assert!(frame(&mut r) != first, "track {track}: the line froze during the drag");
    }
}
