//! The Type tool and the double-click on text on the Program monitor reach the session (Swift `MonitorTextHost`): a click
//! makes point text, a drag area text, a double-click edits the text clip or the caption under the pointer; an empty new text
//! leaves no undo trace, a new one with text is one "Add Text" step.

use super::tests::{root, session};
use super::*;
use sq_draw::InputModifiers;
use sq_editor_session::{CreateToolMode, TimelineTool};

pub(super) fn clips(s: &EditorSession) -> Vec<sq_core_model::Clip> {
    s.active_timeline().map(|t| t.tracks.iter().flat_map(|k| k.clips().to_vec()).collect()).unwrap_or_default()
}

/// A root with a sequence and the given tool, laid out so the monitor shows its picture.
fn armed(tool: TimelineTool) -> (AppRoot, crate::test_rig::Rig) {
    // Layout needs the bundled fonts (the Swift package folder, as sq-text's own tests use).
    sq_text::portable_font_match::set_fonts_root(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Packages/SQText/Sources/SQText/Resources/Fonts"),
    );
    let mut s = session();
    s.add_sequence(None, None, None);
    let mut rig = crate::test_rig::Rig::new(s);
    let mut r = root().with_graphics(crate::GraphicsHost::new());
    {
        let t = r.timeline.inner().panel.tool_state_mut();
        t.tool = tool;
        t.create_mode = CreateToolMode::Text;
    }
    r.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut rig.cx());
    r.sync(&rig.session);
    (r, rig)
}

pub(super) fn at(r: &AppRoot, f: (f64, f64)) -> (f32, f32) {
    let c = r.monitor.panel.canvas_rect();
    ((c.min_x() + c.width * f.0) as f32, (c.min_y() + c.height * f.1) as f32)
}

pub(super) fn press(r: &mut AppRoot, rig: &mut crate::test_rig::Rig, from: (f32, f32), to: Option<(f32, f32)>) {
    let none = InputModifiers::NONE;
    r.handle(&InputEvent::MouseDown { x: from.0, y: from.1, modifiers: none }, &mut rig.cx());
    let end = to.unwrap_or(from);
    if to.is_some() {
        r.handle(&InputEvent::MouseDragged { x: end.0, y: end.1, modifiers: none }, &mut rig.cx());
    }
    r.handle(&InputEvent::MouseUp { x: end.0, y: end.1 }, &mut rig.cx());
    r.pump(&mut rig.cx());
}

pub(super) fn key(r: &mut AppRoot, rig: &mut crate::test_rig::Rig, key: sq_draw::InputKey) {
    r.handle(&InputEvent::KeyDown { key, modifiers: InputModifiers::NONE }, &mut rig.cx());
    r.pump(&mut rig.cx());
}

fn text_of(clip: &sq_core_model::Clip) -> String {
    sq_text::text_generator::TextGenerator::decode(clip.generator.as_ref().expect("text clip")).expect("decodes").0.text
}

#[test]
fn a_type_click_makes_point_text_in_one_undo_step_and_the_field_opens() {
    let (mut r, mut rig) = armed(TimelineTool::Type);
    let depth = rig.session.undo_depth();
    let p = at(&r, (0.5, 0.5));
    press(&mut r, &mut rig, p, None);
    assert!(r.monitor.panel.text_field.is_editing(), "the field is open on the new text");
    let made = clips(&rig.session);
    assert_eq!(made.len(), 1, "one Graphic clip");
    let layers = &made[0].graphics().expect("a Graphic").layers;
    assert_eq!(layers.len(), 1);
    // Esc ends the edit: the text stays, the whole add is one undo step.
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert!(!r.monitor.panel.text_field.is_editing());
    assert_eq!(clips(&rig.session).len(), 1);
    assert_eq!(rig.session.undo_depth(), depth + 1, "one undo step");
    assert!(rig.session.undo());
    assert!(clips(&rig.session).is_empty());
}

#[test]
fn typing_replaces_the_new_text_and_an_empty_new_text_leaves_no_trace() {
    let (mut r, mut rig) = armed(TimelineTool::Type);
    let depth = rig.session.undo_depth();
    let p = at(&r, (0.5, 0.5));
    press(&mut r, &mut rig, p, None);
    // The new text is selected: Backspace empties it, ending it then withdraws everything.
    key(&mut r, &mut rig, sq_draw::InputKey::Backspace);
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert!(clips(&rig.session).is_empty(), "an empty new text leaves no clip");
    assert_eq!(rig.session.undo_depth(), depth, "and no undo step");
}

#[test]
fn a_type_drag_makes_area_text() {
    let (mut r, mut rig) = armed(TimelineTool::Type);
    let (a, b) = (at(&r, (0.25, 0.25)), at(&r, (0.75, 0.75)));
    press(&mut r, &mut rig, a, Some(b));
    let made = clips(&rig.session);
    assert_eq!(made.len(), 1);
    let layer = &made[0].graphics().expect("a Graphic").layers[0];
    let sq_core_model::GraphicsContent::Text { generator } = &layer.content else { panic!("a text layer") };
    let template = sq_text::text_generator::TextGenerator::decode(generator).expect("decodes").0;
    assert!(template.box_.is_some(), "area text has a box");
}

#[test]
fn a_double_click_on_a_text_clip_edits_it() {
    let (mut r, mut rig) = armed(TimelineTool::Selection);
    let template = sq_text::text_template::TextTemplate::new("Title", "Hello", Default::default());
    let id =
        rig.session.add_text_clip(&template, None, None, sq_core_time::Time::seconds(5), None, false).expect("clip");
    rig.session.set_selection([id].into(), Default::default());
    r.sync(&rig.session);
    let p = at(&r, (0.5, 0.5));
    rig.ui.now = 10.0;
    press(&mut r, &mut rig, p, None);
    rig.ui.now += 0.2;
    press(&mut r, &mut rig, p, None);
    assert!(r.monitor.panel.text_field.is_editing(), "the second press opens the field");
    key(&mut r, &mut rig, sq_draw::InputKey::Backspace);
    assert_eq!(text_of(&clips(&rig.session)[0]), "Hell", "typing reaches the clip at once");
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert!(!r.monitor.panel.text_field.is_editing());
}

#[test]
fn a_double_click_on_a_caption_edits_it() {
    use sq_core_model::CaptionItem;
    use sq_core_time::{Time, TimeRange};
    let (mut r, mut rig) = armed(TimelineTool::Selection);
    let item = CaptionItem {
        id: rig.session.ids.next_id(),
        lines: vec!["Hi there".to_string()],
        range: TimeRange::from_end(Time::new(0, 1), Time::new(5, 1)),
        style_ref: "default".to_string(),
        animation_ref: String::new(),
        style_overridden: false,
        words: Vec::new(),
        position: None,
    };
    let id = item.id;
    assert!(rig.session.add_captions(vec![item.clone()]));
    r.sync(&rig.session);
    let tl = rig.session.display_timeline().expect("sequence");
    let library = sq_text::caption_presets::CaptionLookRegistry::shared().library_for_project(rig.session.project());
    let rect = sq_editor_session::CaptionMonitorHit::text_rect(&item, &tl.format, &library);
    let c = r.monitor.panel.canvas_rect();
    let k = c.width / f64::from(tl.format.width as u32);
    let p =
        ((c.mid_x() + (rect.x + rect.width / 2.0) * k) as f32, (c.mid_y() + (rect.y + rect.height / 2.0) * k) as f32);
    rig.ui.now = 10.0;
    press(&mut r, &mut rig, p, None);
    rig.ui.now += 0.2;
    press(&mut r, &mut rig, p, None);
    assert!(r.monitor.panel.text_field.is_editing(), "the field opens over the caption");
    key(&mut r, &mut rig, sq_draw::InputKey::Backspace);
    assert_eq!(rig.session.caption_item(id).map(|c| c.lines.join("\n")).as_deref(), Some("Hi ther"));
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert!(!r.monitor.panel.text_field.is_editing());
}

/// Two quick presses at a window point.
fn double_click(r: &mut AppRoot, rig: &mut crate::test_rig::Rig, p: (f32, f32)) {
    r.sync(&rig.session);
    r.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut rig.cx());
    rig.ui.now += 5.0; // a double-click of its own
    let now = rig.ui.now;
    r.timeline.inner().panel.clock = Box::new(move || now);
    press(r, rig, p, None);
    press(r, rig, p, None);
    r.sync(&rig.session);
}

/// Types "a" and ends the edit with Esc.
fn type_a(r: &mut AppRoot, rig: &mut crate::test_rig::Rig) {
    assert!(r.monitor.panel.text_field.is_editing(), "the field is open");
    key(r, rig, sq_draw::InputKey::Character('a'));
    key(r, rig, sq_draw::InputKey::Escape);
    assert!(!r.monitor.panel.text_field.is_editing());
}

/// The window point on the body of a clip, at 60 % of its length.
fn on_clip(r: &mut AppRoot, rig: &crate::test_rig::Rig, id: sq_core_time::Id) -> (f32, f32) {
    let t = rig.session.active_timeline().expect("sequence");
    let track = t.tracks.iter().find(|t| t.clips().iter().any(|c| c.id == id)).expect("track");
    let c = track.clips().iter().find(|c| c.id == id).expect("clip").timeline();
    let p = &r.timeline.inner().panel;
    (p.pixel_x(c.start + sq_core_time::Time::scaled_int(c.duration, 3, 5)), p.pixel_y_body_of(track.id).expect("row"))
}

fn layer_texts(rig: &crate::test_rig::Rig) -> Vec<String> {
    let made = clips(&rig.session);
    let doc = made.iter().find_map(|c| c.graphics()).expect("a Graphic");
    doc.layers
        .iter()
        .map(|l| match &l.content {
            sq_core_model::GraphicsContent::Text { generator } => {
                sq_text::text_generator::TextGenerator::decode(generator).expect("decodes").0.text
            }
            _ => String::new(),
        })
        .collect()
}

#[test]
fn a_double_click_on_a_text_clip_in_the_timeline_edits_it_at_a_time_it_shows() {
    use sq_core_time::Time;
    let (mut r, mut rig) = armed(TimelineTool::Selection);
    let template = sq_text::text_template::TextTemplate::new("Title", "Hello", Default::default());
    let id = rig.session.add_text_clip(&template, Some(Time::seconds(2)), None, Time::seconds(5), None, false);
    let id = id.expect("clip");
    rig.session.seek(Time::ZERO);
    r.sync(&rig.session);
    let depth = rig.session.undo_depth();
    let p = on_clip(&mut r, &rig, id);
    double_click(&mut r, &mut rig, p);
    assert!(r.monitor.panel.text_field.is_editing(), "the field opens");
    let at = rig.session.playhead();
    assert!(at >= Time::seconds(2) && at < Time::seconds(7), "the playhead went into the clip: {at:?}");
    type_a(&mut r, &mut rig);
    assert_eq!(text_of(&clips(&rig.session)[0]), "Helloa");
    assert_eq!(rig.session.undo_depth(), depth + 1, "typing is one undo step");
    // Inside the clip the playhead stays where it is.
    rig.session.seek(Time::seconds(3));
    let inside = rig.session.playhead();
    double_click(&mut r, &mut rig, p);
    assert!(r.monitor.panel.text_field.is_editing());
    assert_eq!(rig.session.playhead(), inside);
}

#[test]
fn a_double_click_on_a_graphic_opens_its_lanes_and_with_one_text_its_field() {
    use sq_core_time::Vec2;
    let (mut r, mut rig) = armed(TimelineTool::Selection);
    let clip = {
        let g = &mut r.graphics.as_mut().expect("graphics host").panel().host.editor;
        let clip = g.new_graphics_clip(&mut rig.session).expect("graphic");
        g.add_text_at(&mut rig.session, Vec2::new(0.0, 0.0), "One", None).expect("text");
        g.select(&mut rig.session, BTreeSet::new());
        clip
    };
    r.sync(&rig.session);
    let p = on_clip(&mut r, &rig, clip);
    double_click(&mut r, &mut rig, p);
    assert!(r.timeline.inner().panel.open_item_lanes().contains(&clip));
    type_a(&mut r, &mut rig);
    assert_eq!(layer_texts(&rig), ["Onea"]);

    // With two texts the lanes open; which text is meant shows the double-click on its lane.
    let two = r
        .graphics
        .as_mut()
        .expect("graphics host")
        .panel()
        .host
        .editor
        .add_text_at(&mut rig.session, Vec2::new(0.0, 200.0), "Two", None)
        .expect("text");
    r.sync(&rig.session);
    double_click(&mut r, &mut rig, p);
    assert!(!r.monitor.panel.text_field.is_editing(), "two texts: no guess");
    assert!(r.timeline.inner().panel.open_item_lanes().contains(&clip), "open lanes stay open");
    let lane = r.timeline.inner().panel.pixel_of_item_lane(clip, two).expect("lane");
    double_click(&mut r, &mut rig, lane);
    type_a(&mut r, &mut rig);
    assert_eq!(layer_texts(&rig), ["Onea", "Twoa"]);
}

// MARK: Typing right after a text was made

/// The real root (Look store, key map, Graphics panel) over a rough cut of two clips, the timeline focused.
pub(super) fn rough_cut(tag: &str) -> (AppRoot, crate::test_rig::Rig) {
    sq_text::portable_font_match::set_fonts_root(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Packages/SQText/Sources/SQText/Resources/Fonts"),
    );
    let (mut r, _) = super::not_available_tests::root_in(tag);
    let mut rig = crate::test_rig::Rig::new(super::dead_commands_tests::demo_session(
        super::dead_commands_tests::Scenario::Plain,
    ));
    r.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut rig.cx());
    r.sync(&rig.session);
    r.dock.focus_press(PanelID::Timeline);
    r.pump(&mut rig.cx());
    (r, rig)
}

/// Types as the window hands it over: a key per character, what no key makes (an emoji, a dead key's letter) as the input
/// method's finished text. No turn runs between the keys: that is how fast typing arrives.
pub(super) fn type_text(r: &mut AppRoot, rig: &mut crate::test_rig::Rig, text: &str) {
    use sq_draw::InputKey;
    for c in text.chars() {
        let by_method = !c.is_ascii() && c != 'ö' && c != 'ß';
        rig.ui.typed_text = by_method.then(|| c.to_string());
        let key = match c {
            ' ' => InputKey::Space,
            _ if by_method => InputKey::Character('\0'),
            _ => InputKey::Character(c),
        };
        let modifiers = if c.is_uppercase() { InputModifiers::SHIFT } else { InputModifiers::NONE };
        r.handle(&InputEvent::KeyDown { key, modifiers }, &mut rig.cx());
        rig.ui.typed_text = None;
    }
}

const TYPED: &str = "Größer für 99 € ✅";

/// Start and length of every clip that is no Graphic: what typing must never touch.
fn cut(s: &EditorSession) -> Vec<(sq_core_time::Time, sq_core_time::Time)> {
    clips(s).iter().filter(|c| !c.is_graphics()).map(|c| (c.start, c.duration())).collect()
}

pub(super) fn words(s: &EditorSession) -> Vec<String> {
    let layers = clips(s).into_iter().filter_map(|c| c.graphics().cloned()).flat_map(|d| d.layers);
    layers
        .filter_map(|l| match &l.content {
            sq_core_model::GraphicsContent::Text { generator } => {
                sq_text::text_generator::TextGenerator::decode(generator).ok().map(|t| t.0.text)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn after_add_title_every_key_goes_into_the_title_and_the_cut_stays() {
    for by_menu in [false, true] {
        let (mut r, mut rig) = rough_cut("sq-type-title");
        let before = cut(&rig.session);
        if by_menu {
            r.shell.run_command(&mut rig.cx(), sq_uikit::editor_command::EditorCommand::AddTitle);
        } else {
            let t = InputEvent::KeyDown { key: sq_draw::InputKey::Character('t'), modifiers: InputModifiers::COMMAND };
            assert!(r.handle(&t, &mut rig.cx()));
        }
        let depth = rig.session.undo_depth();
        type_text(&mut r, &mut rig, TYPED);
        r.pump(&mut rig.cx());
        r.sync(&rig.session);
        assert_eq!(cut(&rig.session), before, "the rough cut is untouched");
        assert_eq!(words(&rig.session), [TYPED], "by menu: {by_menu}");
        assert!(r.monitor.panel.text_field.is_editing(), "open until Esc");
        key(&mut r, &mut rig, sq_draw::InputKey::Escape);
        assert!(!r.monitor.panel.text_field.is_editing());
        assert_eq!(rig.session.undo_depth(), depth + 1, "the typing is one step");
        assert!(rig.session.undo());
        assert_eq!(words(&rig.session), ["Title"], "one undo takes the typing back");
        assert!(rig.session.undo());
        assert!(words(&rig.session).is_empty(), "the next one the title");
        assert_eq!(cut(&rig.session), before);
    }
}

/// Cmd+T on a Graphic adds to it and opens the new line, not the first one of the Graphic.
#[test]
fn a_title_that_joins_a_graphic_opens_its_own_text() {
    let (mut r, mut rig) = rough_cut("sq-type-join");
    for typed in ["Eins", "Zwei"] {
        let t = InputEvent::KeyDown { key: sq_draw::InputKey::Character('t'), modifiers: InputModifiers::COMMAND };
        r.handle(&t, &mut rig.cx());
        type_text(&mut r, &mut rig, typed);
        key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    }
    assert_eq!(words(&rig.session), ["Eins", "Zwei"]);
}

/// Return makes the second line of the one text.
#[test]
fn return_in_a_new_title_makes_a_second_line() {
    let (mut r, mut rig) = rough_cut("sq-type-lines");
    let t = InputEvent::KeyDown { key: sq_draw::InputKey::Character('t'), modifiers: InputModifiers::COMMAND };
    r.handle(&t, &mut rig.cx());
    type_text(&mut r, &mut rig, "Eins");
    key(&mut r, &mut rig, sq_draw::InputKey::Enter);
    type_text(&mut r, &mut rig, "Zwei");
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert_eq!(words(&rig.session), ["Eins\nZwei"]);
}

/// Nothing could be made or opened: the keys go nowhere until Esc or a click, never to the timeline.
#[test]
fn keys_after_a_title_that_did_not_open_do_not_reach_the_timeline() {
    let (mut r, mut rig) = rough_cut("sq-type-refused");
    r.graphics = None; // no panel to edit the Graphic with: the field cannot open
    let before = cut(&rig.session);
    let t = InputEvent::KeyDown { key: sq_draw::InputKey::Character('t'), modifiers: InputModifiers::COMMAND };
    r.handle(&t, &mut rig.cx());
    assert!(!r.monitor.panel.text_field.is_editing());
    type_text(&mut r, &mut rig, TYPED);
    r.pump(&mut rig.cx());
    assert_eq!(cut(&rig.session), before);
    let tool = r.timeline.inner().panel.tool_state().tool;
    assert_eq!(tool, TimelineTool::Selection, "no tool letter ran");
    // Esc gives the keys back.
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    key(&mut r, &mut rig, sq_draw::InputKey::Character('c'));
    assert_ne!(r.timeline.inner().panel.tool_state().tool, TimelineTool::Selection, "the shortcuts work again");
}

/// "+ Text" in the Graphics panel and a double-click on a text of the timeline open the field too, the placeholder
/// selected; words of the user's own keep the caret.
#[test]
fn a_text_added_in_a_graphic_and_a_double_clicked_one_take_the_typing() {
    let (mut r, mut rig) = rough_cut("sq-type-panel");
    let clip =
        rig.session.add_graphics_clip(None, None, sq_core_time::Time::seconds(4), Vec::new(), true).expect("a Graphic");
    r.dock.show(PanelID::Graphics);
    r.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut rig.cx());
    r.sync(&rig.session);
    let mut ui = sq_draw::UiCx::new();
    r.graphics.as_mut().expect("panel").panel().with_session(&mut rig.session, |g| {
        let spots = (0..225).flat_map(|y| (0..400).map(move |x| CGPoint::new(f64::from(x) * 4.0, f64::from(y) * 4.0)));
        let p = spots.into_iter().find(|p| g.help(*p).as_deref() == Some("+ Text")).expect("the + Text button");
        g.mouse_down(p, InputModifiers::NONE, Some(1), &mut ui);
        g.mouse_up(p, InputModifiers::NONE, &mut ui);
    });
    r.pump(&mut rig.cx());
    type_text(&mut r, &mut rig, TYPED);
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert_eq!(words(&rig.session), [TYPED]);
    let layer = clips(&rig.session).iter().find(|c| c.id == clip).and_then(|c| c.graphics()).expect("doc").layers[0].id;
    let editor = r.graphics.as_mut().map(|g| &mut g.panel().host.editor);
    r.monitor.edit_timeline_text(&mut rig.session, editor, clip, Some(layer));
    type_text(&mut r, &mut rig, "!");
    key(&mut r, &mut rig, sq_draw::InputKey::Escape);
    assert_eq!(words(&rig.session), [format!("{TYPED}!")]);
}
