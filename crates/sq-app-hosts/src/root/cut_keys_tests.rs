//! The cutting keys on a German Mac keyboard, from the key press to the clip.

use super::german_keys_rig::*;
use super::menu_click_tests::send;
use super::*;
use sq_uikit::editor_command::EditorCommand::{self, self as C};

/// A double-click `inside` points from the tail of the first clip.
fn double_click_the_first_tail(d: &mut Desk, inside: f32) {
    let (x, y) = {
        let t = d.rig.session.active_timeline().expect("sequence");
        let v = t.tracks.iter().find(|k| k.kind == sq_core_model::TrackKind::Video).expect("video track");
        let c = v.clips().first().expect("clip");
        let (track, end) = (v.id, c.timeline().end());
        let p = &d.root.timeline.inner().panel;
        (p.pixel_x(end) - inside, p.pixel_y_body_of(track).expect("row"))
    };
    let modifiers = InputModifiers::NONE;
    send(&mut d.root, &mut d.rig, InputEvent::MouseMoved { x, y });
    for _ in 0..2 {
        send(&mut d.root, &mut d.rig, InputEvent::MouseDown { x, y, modifiers });
        send(&mut d.root, &mut d.rig, InputEvent::MouseUp { x, y });
    }
    d.settle();
}

/// B1: a double-click on a clip's edge turned on a mode nothing showed, and L then moved the cut.
#[test]
fn a_double_click_on_an_edge_selects_the_edge_and_l_plays() {
    on_a_german_mac(|| {
        let mut d = Desk::new();
        let before = d.project();
        double_click_the_first_tail(&mut d, 2.0);
        assert!(d.root.timeline.inner().panel.edge_selection().is_some(), "the edge is selected");
        assert!(!d.root.shell.shell().trim.is_active(), "no mode nobody sees");
        d.press("l", NONE);
        assert!(d.rig.session.is_playing(), "L plays");
        d.press("k", NONE);
        assert!(!d.rig.session.is_playing(), "K stops");
        d.press("right", NONE);
        d.press("j", NONE);
        assert_eq!(d.project(), before, "no key moved the cut");
    });
}

/// B1: no key turns the unseen mode on either.
#[test]
fn no_key_and_no_menu_row_turns_on_a_mode_nothing_shows() {
    use sq_uikit::command_map::CommandMap;
    use sq_uikit::editor_command::EditorCommand as C;
    on_a_german_mac(|| {
        for map in [CommandMap::sq_default(), CommandMap::premiere_default()] {
            assert!(map.binding_for(&C::ToggleTrimMode).is_none());
            for mods in [SHIFT, SHIFT | CTRL, CTRL] {
                let mut d = Desk::with_map(map.clone());
                d.press("t", mods);
                assert!(!d.root.shell.shell().trim.is_active(), "{mods:?}+T");
            }
        }
        let menus = sq_uikit::menu_spec::EditorMenus::all();
        assert!(!menus.iter().any(|m| m.commands().contains(&C::ToggleTrimMode)));
        assert!(!sq_uikit::command_catalog::CommandCatalog::all().contains(&C::ToggleTrimMode), "Quick Apply");
    });
}

// MARK: B2, the cutting keys whatever panel has the keyboard

/// Selects the first clip with its sound.
fn pick_the_first(d: &mut Desk) {
    let t = d.rig.session.active_timeline().expect("sequence");
    let at_zero = |c: &&sq_core_model::Clip| c.start == sq_core_time::Time::ZERO;
    let first: Vec<_> = t.tracks.iter().flat_map(|k| k.clips()).filter(at_zero).map(|c| c.id).collect();
    super::disabled_commands_tests::pick(&mut d.rig.session, &first);
    d.settle();
}

/// A cutting key: the cap, the modifiers held, what the desk needs first.
type CutKey = (&'static str, winit::keyboard::ModifiersState, fn(&mut Desk));

fn cut_keys() -> Vec<CutKey> {
    let plain: fn(&mut Desk) = |_| {};
    let nothing_selected: fn(&mut Desk) = |d| d.rig.session.select(Default::default(), Default::default());
    // Two cuts with a second of media beyond both sides of the cut at 8 s: there is something to roll into.
    fn handles(d: &mut Desk, playhead: sq_core_time::Time) {
        super::trim_edge_tests::give_handles(&mut d.rig);
        d.rig.session.seek(playhead);
        d.settle();
    }
    let after_the_cut: fn(&mut Desk) = |d| handles(d, sq_core_time::Time::new(17, 2));
    let before_the_cut: fn(&mut Desk) = |d| handles(d, sq_core_time::Time::new(15, 2));
    let an_edge: fn(&mut Desk) = |d| {
        handles(d, sq_core_time::Time::new(15, 2));
        super::disabled_commands_tests::select_edge(&mut d.root, &mut d.rig, sq_core_model::ClipEdge::Tail);
    };
    let zoomed: fn(&mut Desk) = |d| {
        d.root.timeline.inner().panel.zoom_in();
    };
    // The first clip lifted, the hole it left clicked.
    let a_gap: fn(&mut Desk) = |d| {
        pick_the_first(d);
        d.press("backspace", NONE);
        let (x, y) = {
            let t = d.rig.session.active_timeline().expect("sequence");
            let v = t.tracks.iter().find(|k| k.kind == sq_core_model::TrackKind::Video).expect("video track");
            let p = &d.root.timeline.inner().panel;
            (p.pixel_x(sq_core_time::Time::seconds(4)), p.pixel_y_body_of(v.id).expect("row"))
        };
        d.click(x, y);
        assert!(d.root.timeline.inner().panel.gap_closes(&d.rig.session), "the hole is selected");
    };
    vec![
        ("backspace", SHIFT, a_gap),
        ("q", NONE, plain),
        ("e", NONE, plain),
        ("w", NONE, an_edge),
        ("q", OPT, plain),
        ("w", OPT, plain),
        ("q", SHIFT, after_the_cut),
        ("w", SHIFT, before_the_cut),
        ("s", NONE, plain),
        ("d", NONE, nothing_selected),
        ("g", NONE, plain),
        ("k", CMD, plain),
        ("k", CMD | SHIFT, plain),
        ("backspace", SHIFT, plain),
        ("+", NONE, plain),
        ("-", NONE, zoomed),
        ("#", NONE, zoomed),
    ]
}

/// The panels a click can leave the keyboard in while cutting.
const PANELS: [PanelID; 9] = [
    PanelID::ProgramMonitor,
    PanelID::SourceMonitor,
    PanelID::EffectControls,
    PanelID::Effects,
    PanelID::Project,
    PanelID::Library,
    PanelID::Text,
    PanelID::Graphics,
    PanelID::AudioMeter,
];

fn cut_with(focus: PanelID, key: &CutKey) -> (Vec<(&'static str, String)>, bool) {
    let mut d = Desk::new();
    (key.2)(&mut d);
    d.focus(focus);
    let before = d.cut();
    d.press(key.0, key.1);
    let after = d.cut();
    let changed = before != after;
    (after, changed)
}

#[test]
fn the_cutting_keys_do_the_same_whatever_panel_has_the_keyboard() {
    on_a_german_mac(|| {
        let mut wrong = Vec::new();
        for key in cut_keys() {
            let (name, mods) = (key.0, key.1);
            let (want, changed) = cut_with(PanelID::Timeline, &key);
            assert!(changed, "{mods:?} {name} does nothing even in the timeline");
            for focus in PANELS {
                let (got, _) = cut_with(focus, &key);
                for (a, b) in want.iter().zip(&got).filter(|(a, b)| a != b) {
                    let cut = |s: &str| s.chars().take(160).collect::<String>();
                    wrong.push(format!("{mods:?} {name} in {focus:?}: {} {} not {}", a.0, cut(&b.1), cut(&a.1)));
                }
            }
        }
        assert!(wrong.is_empty(), "{} differences: {wrong:#?}", wrong.len());
    });
}

/// Ripple Delete with something picked in the focused panel means that, or nothing; never a clip.
#[test]
fn shift_delete_never_reaches_a_clip_while_the_panel_has_its_own_pick() {
    on_a_german_mac(|| {
        // A file in the Project panel: neither the file nor a clip goes, and a line says why.
        let mut d = Desk::new();
        let media = d.rig.session.project().media.first().expect("media").id;
        d.root.project.view().select(vec![sq_core_model::BinItemRef::Media(media)]);
        d.focus(PanelID::Project);
        let before = d.project();
        d.press("backspace", SHIFT);
        assert_eq!(d.project(), before, "a file is selected in the Project panel");

        // An effect in Controls: the effect goes, the clip stays.
        let mut d = Desk::new();
        d.pick_an_effect();
        let clips = d.video();
        d.press("backspace", SHIFT);
        assert_eq!(d.video(), clips, "an effect is selected in Controls");
    });
}

/// A desk with one clip selected (with two, Controls shows no values) and `panel` focused.
fn desk_at(panel: PanelID) -> Desk {
    let mut d = Desk::new();
    let first = super::disabled_commands_tests::clip_ids(&d.rig.session)[0];
    super::disabled_commands_tests::pick(&mut d.rig.session, &[first]);
    d.focus(panel);
    d
}

/// Where a click may open a field of `panel`: the value column of Controls, else everywhere.
fn places_to_type(panel: PanelID) -> Vec<CGPoint> {
    let d = desk_at(panel);
    let f = d.root.dock.content_frame(panel).expect("docked");
    let values = sq_uikit::controls_grid::ControlsGrid::value_column(0) + 10.0;
    let (left, step) = if panel == PanelID::EffectControls { (values, f.width) } else { (12.0, 60.0) };
    let mut out = Vec::new();
    let mut y = f.y + 4.0;
    while y < f.max_y().min(f.y + 260.0) {
        let mut x = f.x + left;
        while x < f.max_x() {
            out.push(CGPoint::new(x, y));
            x += step;
        }
        y += 9.0;
    }
    out
}

/// A field that types keeps the cutting keys: the letters are text and Shift+Delete and Cmd+K never cut behind it.
#[test]
fn typing_in_a_field_never_cuts() {
    let keys = [
        ("q", NONE),
        ("w", NONE),
        ("e", NONE),
        ("s", NONE),
        ("d", NONE),
        ("g", NONE),
        ("ü", NONE),
        ("+", NONE),
        ("-", NONE),
        ("#", NONE),
        ("5", OPT), // [ and ] on a German keyboard
        ("6", OPT),
        ("q", SHIFT),
        ("w", SHIFT),
        ("q", OPT),
        ("w", OPT),
        ("backspace", SHIFT),
        ("k", CMD),
        ("k", CMD | SHIFT),
        ("a", NONE), // the tool letters and the single-key commands
        ("b", NONE),
        ("c", NONE),
        ("f", NONE),
        ("h", NONE),
        ("i", NONE),
        ("m", NONE),
        ("n", NONE),
        ("o", NONE),
        ("p", NONE),
        ("r", NONE),
        ("t", NONE),
        ("u", NONE),
        ("v", NONE),
        ("x", NONE),
        ("y", NONE),
        ("z", NONE),
    ];
    on_a_german_mac(|| {
        let mut wrong = Vec::new();
        for panel in [PanelID::EffectControls, PanelID::Effects, PanelID::Library, PanelID::MarkerList] {
            let mut d = desk_at(panel);
            let mut opened = false;
            for at in places_to_type(panel) {
                d.click(at.x as f32, at.y as f32);
                if !d.types() {
                    if d.is_disturbed(panel) {
                        d = desk_at(panel);
                    }
                    continue;
                }
                opened = true;
                for (cap, mods) in keys {
                    // A chord closes the field; each key meets an open one.
                    let mut d = desk_at(panel);
                    d.click(at.x as f32, at.y as f32);
                    assert!(d.types(), "{panel:?}: the field opens again");
                    let before = d.cut();
                    d.press(cap, mods);
                    for (a, _) in before.iter().zip(&d.cut()).filter(|(a, b)| a != b) {
                        wrong.push(format!("{panel:?}: {mods:?} {cap} changed {}", a.0));
                    }
                }
                break;
            }
            assert!(opened, "no field found in {panel:?}");
        }
        assert!(wrong.is_empty(), "{} keys cut: {wrong:#?}", wrong.len());
    });
}

/// Dead keys, the accents made with them and the emoji picker: in a field of any panel they are text too, and with no field
/// open they do nothing to the cut.
#[test]
fn accents_and_emoji_never_cut() {
    on_a_german_mac(|| {
        let mut wrong = Vec::new();
        let mut seen = Vec::new();
        for panel in PanelID::ALL {
            let mut d = desk_at(panel);
            if d.root.dock.content_frame(panel).is_none() {
                continue;
            }
            let mut check = |d: &mut Desk, open: bool| {
                let at = if open { "a field" } else { "no field" };
                let before = d.cut();
                for text in ["é", "Ê", "ñ", "🎬", "👨‍👩‍👧", "日本語", "e", "q"] {
                    d.commit(text);
                    if d.cut() != before {
                        wrong.push(format!("{panel:?}, {at}: the text {text}"));
                    }
                }
                if !open {
                    return;
                }
                for (cap, mods) in [("^", NONE), ("´", NONE), ("´", SHIFT), ("^", SHIFT), ("n", OPT), ("u", OPT)] {
                    d.press(cap, mods);
                    if d.cut() != before {
                        wrong.push(format!("{panel:?}, {at}: the dead key {mods:?} {cap}"));
                    }
                }
            };
            check(&mut d, false);
            for at in places_to_type(panel) {
                d.click(at.x as f32, at.y as f32);
                if d.types() {
                    seen.push(panel);
                    check(&mut d, true);
                    break;
                }
                if d.is_disturbed(panel) {
                    d = desk_at(panel);
                }
            }
        }
        for panel in [PanelID::EffectControls, PanelID::Effects, PanelID::Library, PanelID::MarkerList] {
            assert!(seen.contains(&panel), "no field found in {panel:?}: {seen:?}");
        }
        assert!(wrong.is_empty(), "{} texts cut: {wrong:#?}", wrong.len());
    });
}

// MARK: B4, the keys a German Mac keyboard really has

/// The command a press runs with the timeline focused, along the app's way from the key event to the key map.
fn command_of(cap: &str, mods: winit::keyboard::ModifiersState, focus: PanelID) -> Option<EditorCommand> {
    let (key, _, modifiers) = pressed(cap, mods)?;
    let map = sq_uikit::command_map::CommandMap::sq_default_for(sq_os::Platform::Mac);
    sq_draw_shell::ShellKeys::command(key, modifiers, Some(focus), &map, true)
}

/// Premiere's German set, one line per key, each with the real German key event.
#[test]
fn the_german_keys_are_premieres() {
    on_a_german_mac(|| {
        let both = CMD | SHIFT;
        let want = [
            ("ü", NONE, C::MaximizePanel),
            ("ü", SHIFT, C::MaximizeActivePanel),
            ("^", NONE, C::MaximizePanel),
            ("ö", NONE, C::AudioGainDown),
            ("ä", NONE, C::AudioGainUp),
            ("ö", SHIFT, C::AudioGainDown6),
            ("ä", SHIFT, C::AudioGainUp6),
            ("<", NONE, C::MarkSelection),
            ("#", NONE, C::ZoomFit),
            ("+", NONE, C::ZoomIn),
            ("-", NONE, C::ZoomOut),
            ("´", CMD, C::Lift),
            ("ä", CTRL, C::Extract),
            ("7", both, C::NewBin),
            ("backspace", OPT, C::RippleDelete),
            ("backspace", SHIFT, C::RippleDelete),
            ("9", CMD, C::ToggleAudioTargets),
            ("0", CMD, C::ToggleVideoTargets),
            ("right", SHIFT, C::StepForward5),
            ("q", NONE, C::RippleTrimPrevious),
            ("e", NONE, C::RippleTrimNext),
            ("z", CMD, C::Undo),
            ("z", both, C::Redo),
        ];
        let wrong: Vec<_> = want
            .iter()
            .map(|(cap, mods, want)| (cap, mods, want, command_of(cap, *mods, PanelID::Timeline)))
            .filter(|(_, _, want, got)| Some(**want) != *got)
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}

/// A key a menu, a tooltip or the shortcut window shows is a key of this keyboard, and pressing it runs that command.
#[test]
fn every_shown_key_can_be_pressed_on_a_german_mac() {
    use sq_uikit::key_binding::{Key, KeyModifiers as M};
    use sq_uikit::key_binding_text::KeyBindingText;
    on_a_german_mac(|| {
        let map = sq_uikit::command_map::CommandMap::sq_default_for(sq_os::Platform::Mac);
        let (mut wrong, mut without) = (Vec::new(), std::collections::BTreeSet::new());
        for e in &map.entries {
            let Key::Char(_) = e.binding.key else { continue };
            if !map.is_pressable_on(e, sq_os::Platform::Mac) {
                without.insert(format!("{:?} {}", e.scope, KeyBindingText::mac(&e.binding)));
                continue;
            }
            let text = KeyBindingText::text(&e.binding, sq_os::Platform::Mac);
            let shown = KeyBindingText::parse_mac(&text).unwrap_or_else(|| panic!("no key text: {text}"));
            let Key::Char(cap) = shown.key else { panic!("{text}") };
            let mut mods = NONE;
            for (m, w) in [(M::COMMAND, CMD), (M::OPTION, OPT), (M::SHIFT, SHIFT), (M::CONTROL, CTRL)] {
                if shown.modifiers.contains(m) {
                    mods |= w;
                }
            }
            for focus in e.scope.foci() {
                let focus = focus.unwrap_or(PanelID::Timeline);
                let got = command_of(&cap.to_string(), mods, focus);
                let own = map.command_for(&e.binding, Some(focus));
                if got != own {
                    wrong.push(format!("{text} in {focus:?} runs {got:?}, not {own:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // The commands without a key there show none.
        println!("no key: {without:?}");
        assert!(without.len() <= 6, "{without:?}");
    });
}

/// Shift with a step key is five frames, as in Premiere, for the playhead and for a clip.
#[test]
fn shift_steps_five_frames() {
    on_a_german_mac(|| {
        let mut d = Desk::new();
        let frame = d.rig.session.active_timeline().expect("sequence").frame_duration();
        let start = d.rig.session.playhead();
        d.press("right", SHIFT);
        assert_eq!(d.rig.session.playhead(), start + frame * 5);
        d.press("left", SHIFT);
        assert_eq!(d.rig.session.playhead(), start);
        assert_eq!(C::StepForward5.title(), "Step Forward 5 Frames");
    });
}

/// Option+Delete closes the hole like Shift+Delete, in one undo step.
#[test]
fn option_delete_ripples() {
    on_a_german_mac(|| {
        let mut d = Desk::new();
        pick_the_first(&mut d);
        let before = d.project();
        d.press("backspace", OPT);
        assert_eq!(d.video().iter().map(|c| c.0).collect::<Vec<_>>(), [0.0], "the second clip moved up to the start");
        assert!(d.rig.session.undo());
        assert_eq!(d.project(), before, "one step");
    });
}

/// A key the user gave another command does what the shortcut window says, also for the tool letters and the zoom keys.
#[test]
fn a_rebound_letter_runs_its_new_command_in_the_timeline() {
    use sq_uikit::command_map::CommandMap;
    use sq_uikit::editor_command::{CommandScope, EditorTool};
    use sq_uikit::key_binding::{Key, KeyBinding, KeyModifiers as M};
    use sq_uikit::keymap_store::{Keymap, KeymapOverride};
    on_a_german_mac(|| {
        let g = CommandScope::Global;
        let key = |c: char| KeyBinding::new(Key::Char(c), M::EMPTY);
        let map = Keymap::apply(
            &[
                KeymapOverride::new(g, &key('b'), Some(&C::Tool(EditorTool::Razor))),
                KeymapOverride::new(g, &key('c'), Some(&C::SelectClipAtPlayhead)),
                KeymapOverride::new(g, &key('-'), Some(&C::ToggleSnapping)),
            ],
            &CommandMap::sq_default_for(sq_os::Platform::Mac),
        );
        let mut d = Desk::with_map(map);
        let get = |d: &mut Desk, what: &str| d.cut().into_iter().find(|(n, _)| *n == what).expect("fact").1;
        d.press("b", NONE);
        assert_eq!(get(&mut d, "tool"), "Razor");
        d.press("v", NONE);
        d.press("c", NONE);
        assert_eq!(get(&mut d, "tool"), "Selection", "C is no tool any more");
        let zoom = get(&mut d, "zoom");
        let snapping = get(&mut d, "snapping");
        d.press("-", NONE);
        assert_eq!(get(&mut d, "zoom"), zoom, "- does not zoom any more");
        assert_ne!(get(&mut d, "snapping"), snapping, "- is Snap");
    });
}

/// While a text is open on the monitor every plain key is text, also before the first frame drew its field, whatever panel
/// has the keyboard: no letter picks a tool, trims, zooms or plays.
#[test]
fn a_text_open_on_the_monitor_takes_every_letter() {
    let plain = "abcdefghijklmnopqrstuvwxyzäöüß0123456789+-#<,.";
    on_a_german_mac(|| {
        for drawn in [false, true] {
            for panel in [PanelID::Timeline, PanelID::ProgramMonitor, PanelID::EffectControls, PanelID::Project] {
                let mut d = Desk::new();
                let template = sq_text::text_template::TextTemplate::new("Title", "Hello", Default::default());
                let s = &mut d.rig.session;
                let at = Some(sq_core_time::Time::seconds(2));
                let id =
                    s.add_text_clip(&template, at, None, sq_core_time::Time::seconds(3), None, false).expect("text");
                d.focus(panel);
                d.root.monitor.edit_timeline_text(&mut d.rig.session, None, id, None);
                if drawn {
                    d.draw();
                }
                assert!(d.root.monitor.is_text_editing());
                let others = |d: &mut Desk| {
                    let t = d.rig.session.active_timeline().expect("sequence");
                    let clips = t.tracks.iter().flat_map(|k| k.clips()).filter(|c| c.id != id);
                    let cut: Vec<_> = clips.map(|c| (c.id, c.start, c.duration())).collect();
                    let rest = d.cut().into_iter().filter(|(n, _)| !["clips", "undo"].contains(n)).collect::<Vec<_>>();
                    (cut, rest, d.rig.session.is_playing())
                };
                let before = others(&mut d);
                for c in plain.chars() {
                    for mods in [NONE, SHIFT] {
                        d.press(&c.to_string(), mods);
                        assert!(d.root.monitor.is_text_editing(), "{panel:?}: {mods:?} {c} closed the text");
                        assert_eq!(others(&mut d), before, "{panel:?}, drawn {drawn}: {mods:?} {c}");
                    }
                }
                for text in ["é", "🎬", "日本語"] {
                    assert!(d.commit(text), "{panel:?}: {text}");
                    assert_eq!(others(&mut d), before, "{panel:?}, drawn {drawn}: {text}");
                }
                d.press("space", NONE);
                assert_eq!(others(&mut d), before, "{panel:?}: space");
            }
        }
    });
}

// MARK: F19, a dialog by keyboard

/// The recovery question in the whole window, pressed on a German Mac keyboard.
#[test]
fn the_recovery_question_is_answered_by_keyboard() {
    use sq_uikit::sqdialog_model::SQDialogResponse as R;
    on_a_german_mac(|| {
        let cases: [(&[(&str, _)], R); 6] = [
            (&[("enter", NONE)], R::FIRST),
            (&[("esc", NONE)], R::THIRD),
            (&[("tab", NONE), ("space", NONE)], R::SECOND),
            (&[("tab", NONE), ("enter", NONE)], R::SECOND),
            (&[("tab", SHIFT), ("space", NONE)], R::SECOND),
            (&[("tab", NONE), ("tab", NONE), ("space", NONE)], R::FIRST),
        ];
        for (keys, want) in cases {
            let mut d = Desk::new();
            let before = d.cut();
            let mut q = sq_draw_shell::ShellHost::recovery_dialog("Trip", "today");
            let got = std::rc::Rc::new(std::cell::Cell::new(None));
            let sink = std::rc::Rc::clone(&got);
            q.completion = Some(Box::new(move |r| sink.set(Some(r))));
            d.root.show_dialog(q);
            d.draw();
            for (cap, mods) in keys {
                d.press(cap, *mods);
            }
            assert_eq!(got.get(), Some(want), "{keys:?}");
            assert_eq!(d.cut(), before, "{keys:?} reached the timeline");
        }
    });
}
