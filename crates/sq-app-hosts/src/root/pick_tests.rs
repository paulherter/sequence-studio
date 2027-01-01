//! A click on the Program picture selects the topmost visible thing under the pointer, whatever track is targeted, also
//! while the clip below is selected; a double-click opens its words.

use super::text_tool_tests::{at, clips, key, press, rough_cut, type_text, words};
use super::*;
use sq_core_time::{Id, Time};
use sq_editor_session::TrackToggle;

type Rig = crate::test_rig::Rig;

const MIDDLE: (f64, f64) = (0.5, 0.5);
const BESIDE: (f64, f64) = (0.05, 0.05);

/// The rough cut with V1 targeted alone, as it is while cutting, and nothing selected.
fn cut(tag: &str) -> (AppRoot, Rig) {
    let (r, mut rig) = rough_cut(tag);
    target_v1(&mut rig);
    rig.session.select(BTreeSet::new(), BTreeSet::new());
    (r, rig)
}

fn target_v1(rig: &mut Rig) {
    let tracks: Vec<_> = rig.session.active_timeline().expect("sequence").tracks.to_vec();
    let mut first = true;
    for t in tracks.iter().filter(|t| t.kind == sq_core_model::TrackKind::Video) {
        if t.is_targeted != std::mem::take(&mut first) {
            rig.session.toggle_tracks(t.id, TrackToggle::Target, false);
        }
    }
}

fn title(rig: &mut Rig, text: &str) -> Id {
    let style = sq_text::caption_presets::CaptionPresetLibrary::built_in().style(Some("title"));
    let template = sq_text::text_template::TextTemplate::new("Text", text, style);
    let id = rig.session.add_text_clip(&template, None, None, Time::seconds(5), None, true).expect("title");
    target_v1(rig);
    rig.session.select(BTreeSet::new(), BTreeSet::new());
    id
}

/// A text in the selected Graphic, not opened for typing.
fn add_text(r: &mut AppRoot, rig: &mut Rig, text: &str) {
    r.sync(&rig.session);
    let editor = &mut r.graphics.as_mut().expect("panel").panel().host.editor;
    editor.sync(&mut rig.session);
    editor.add_text(&mut rig.session, text);
    editor.take_text_to_type();
}

fn track_of(rig: &Rig, clip: Id) -> sq_core_model::Track {
    let tl = rig.session.active_timeline().expect("sequence");
    tl.tracks.iter().find(|t| t.clip(clip).is_some()).expect("track").clone()
}

fn click(r: &mut AppRoot, rig: &mut Rig, f: (f64, f64)) -> Vec<Id> {
    r.sync(&rig.session);
    let p = at(r, f);
    press(r, rig, p, None);
    r.sync(&rig.session);
    rig.session.selection().iter().copied().collect()
}

/// The video clip under the playhead.
fn video(rig: &Rig) -> Id {
    let now = rig.session.playhead();
    let v = |c: &sq_core_model::Clip| c.kind == sq_core_model::TrackKind::Video && c.generator.is_none();
    clips(&rig.session).iter().find(|c| v(c) && !c.is_graphics() && c.timeline().contains(now)).expect("video").id
}

#[test]
fn a_click_on_a_title_over_video_selects_the_title_and_one_beside_it_the_video() {
    let (mut r, mut rig) = cut("sq-pick-title");
    let below = video(&rig);
    let t = title(&mut rig, "Hello");
    assert!(!track_of(&rig, t).is_targeted && track_of(&rig, below).is_targeted);
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [t]);
    assert!(click(&mut r, &mut rig, BESIDE).contains(&below));
    assert!(!rig.session.selection().contains(&t));
    // The video is selected now, its transform box covers the picture: the title above it still takes the click.
    rig.ui.now += 1.0;
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [t]);
}

#[test]
fn of_two_titles_over_each_other_the_upper_one_wins_where_it_has_letters() {
    let (mut r, mut rig) = cut("sq-pick-two");
    let lower = title(&mut rig, "WWWWWWWWWW");
    let upper = title(&mut rig, "o");
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [upper]);
    rig.ui.now += 1.0;
    assert_eq!(click(&mut r, &mut rig, (0.4, 0.5)), [lower]);
    rig.ui.now += 1.0;
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [upper], "also while the lower one is selected");
}

#[test]
fn a_text_inside_a_graphic_is_picked_with_its_layer_and_a_double_click_opens_it() {
    let (mut r, mut rig) = cut("sq-pick-graphic");
    let g = rig.session.add_graphics_clip(None, None, Time::seconds(4), Vec::new(), true).expect("a Graphic");
    add_text(&mut r, &mut rig, "Hello");
    target_v1(&mut rig);
    let below = video(&rig);
    rig.session.select(BTreeSet::from([below]), BTreeSet::new());
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [g]);
    let picked = rig.session.graphic_layer_selection().expect("the layer is picked too");
    assert_eq!((picked.clip, picked.layers.len()), (g, 1));
    // The second press at once.
    click(&mut r, &mut rig, MIDDLE);
    assert!(r.monitor.is_text_editing(), "a double-click opens the words");
    type_text(&mut r, &mut rig, "!");
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert_eq!(words(&rig.session).len(), 1);
    assert!(words(&rig.session)[0].contains('!'));
}

#[test]
fn a_double_click_opens_the_upper_title_not_a_graphic_below_it() {
    let (mut r, mut rig) = cut("sq-pick-double");
    let g = rig.session.add_graphics_clip(None, None, Time::seconds(4), Vec::new(), true).expect("a Graphic");
    add_text(&mut r, &mut rig, "WWWW");
    let t = title(&mut rig, "WWWW");
    let index = |rig: &Rig, c: Id| {
        rig.session.active_timeline().expect("sequence").tracks.iter().position(|t| t.clip(c).is_some())
    };
    assert!(index(&rig, t) > index(&rig, g), "the title lies on top");
    click(&mut r, &mut rig, MIDDLE);
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [t]);
    assert!(r.monitor.is_text_editing());
    type_text(&mut r, &mut rig, "!");
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert_eq!(words(&rig.session), ["WWWW"], "the Graphic below is untouched");
}

#[test]
fn a_hidden_or_locked_title_lets_the_click_through() {
    for toggle in [TrackToggle::Visible, TrackToggle::Lock] {
        let (mut r, mut rig) = cut("sq-pick-locked");
        let below = video(&rig);
        let t = title(&mut rig, "Hello");
        let track = track_of(&rig, t).id;
        rig.session.toggle_tracks(track, toggle, false);
        let picked = click(&mut r, &mut rig, MIDDLE);
        assert!(picked.contains(&below) && !picked.contains(&t));
        // A double-click on it opens nothing.
        click(&mut r, &mut rig, MIDDLE);
        assert!(!r.monitor.is_text_editing());
    }
}

/// An adjustment layer has no picture of its own: it never catches a click.
#[test]
fn a_click_goes_through_an_adjustment_layer() {
    let (mut r, mut rig) = cut("sq-pick-adjust");
    let below = video(&rig);
    let upper = title(&mut rig, "Hello");
    assert!(rig.session.add_adjustment_layer(None, None, Time::seconds(5)).is_some(), "an adjustment layer");
    target_v1(&mut rig);
    rig.session.select(BTreeSet::new(), BTreeSet::new());
    assert_eq!(click(&mut r, &mut rig, MIDDLE), [upper]);
    rig.ui.now += 1.0;
    assert!(click(&mut r, &mut rig, BESIDE).contains(&below));
}
