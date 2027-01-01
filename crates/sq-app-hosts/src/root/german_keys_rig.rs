//! A German Mac keyboard in front of the whole root: a cap is pressed the way the window gets it from winit (the layout's
//! character, the key's place, the typed text), goes through the window's own key rule, the focused panel, the key map and
//! the command, and the test looks at what the user would see change.

use super::dead_commands_tests::{Scenario, demo_session};
use super::disabled_commands_tests::frame;
use super::menu_click_tests::send;
use super::*;
use crate::test_rig::Rig;
use sq_draw::pointer::modifiers_for;
use sq_draw::window_keys::{self, Stroke};
use sq_os::Platform;
use sq_os::keyboard::ActiveKeyboard;
use sq_uikit::command_map::CommandMap;
use std::sync::Arc;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, NativeKeyCode, PhysicalKey};

pub(super) const NONE: ModifiersState = ModifiersState::empty();
pub(super) const CMD: ModifiersState = ModifiersState::SUPER;
pub(super) const OPT: ModifiersState = ModifiersState::ALT;
pub(super) const SHIFT: ModifiersState = ModifiersState::SHIFT;
pub(super) const CTRL: ModifiersState = ModifiersState::CONTROL;

/// The key of a German Mac keyboard marked `cap`, as winit 0.30 reports it on the Mac: `<` (left of Y) has the key code of the
/// US backquote, `^` (left of 1) has key code 0x0A, which winit has no name for.
fn german(cap: &str) -> (Key, PhysicalKey) {
    let named = |n: NamedKey, c: KeyCode| (Key::Named(n), PhysicalKey::Code(c));
    let code = match cap {
        "space" => return named(NamedKey::Space, KeyCode::Space),
        "left" => return named(NamedKey::ArrowLeft, KeyCode::ArrowLeft),
        "right" => return named(NamedKey::ArrowRight, KeyCode::ArrowRight),
        "up" => return named(NamedKey::ArrowUp, KeyCode::ArrowUp),
        "down" => return named(NamedKey::ArrowDown, KeyCode::ArrowDown),
        "backspace" => return named(NamedKey::Backspace, KeyCode::Backspace),
        "delete" => return named(NamedKey::Delete, KeyCode::Delete),
        "esc" => return named(NamedKey::Escape, KeyCode::Escape),
        "enter" => return named(NamedKey::Enter, KeyCode::Enter),
        "tab" => return named(NamedKey::Tab, KeyCode::Tab),
        // The Mac asks the layout without dead keys (`kUCKeyTranslateNoDeadKeysMask`): the accent is a character.
        "^" => return (Key::Character("^".into()), PhysicalKey::Unidentified(NativeKeyCode::MacOS(0x0A))),
        "´" => KeyCode::Equal,
        "<" => KeyCode::Backquote,
        "ü" => KeyCode::BracketLeft,
        "+" => KeyCode::BracketRight,
        "ö" => KeyCode::Semicolon,
        "ä" => KeyCode::Quote,
        "#" => KeyCode::Backslash,
        "-" => KeyCode::Slash,
        "ß" => KeyCode::Minus,
        "," => KeyCode::Comma,
        "." => KeyCode::Period,
        "a" => KeyCode::KeyA,
        "b" => KeyCode::KeyB,
        "c" => KeyCode::KeyC,
        "d" => KeyCode::KeyD,
        "e" => KeyCode::KeyE,
        "f" => KeyCode::KeyF,
        "g" => KeyCode::KeyG,
        "h" => KeyCode::KeyH,
        "i" => KeyCode::KeyI,
        "j" => KeyCode::KeyJ,
        "k" => KeyCode::KeyK,
        "l" => KeyCode::KeyL,
        "m" => KeyCode::KeyM,
        "n" => KeyCode::KeyN,
        "o" => KeyCode::KeyO,
        "p" => KeyCode::KeyP,
        "q" => KeyCode::KeyQ,
        "r" => KeyCode::KeyR,
        "s" => KeyCode::KeyS,
        "t" => KeyCode::KeyT,
        "u" => KeyCode::KeyU,
        "v" => KeyCode::KeyV,
        "w" => KeyCode::KeyW,
        "x" => KeyCode::KeyX,
        "z" => KeyCode::KeyY,
        "y" => KeyCode::KeyZ,
        "0" => KeyCode::Digit0,
        "1" => KeyCode::Digit1,
        "2" => KeyCode::Digit2,
        "3" => KeyCode::Digit3,
        "4" => KeyCode::Digit4,
        "5" => KeyCode::Digit5,
        "6" => KeyCode::Digit6,
        "7" => KeyCode::Digit7,
        "8" => KeyCode::Digit8,
        "9" => KeyCode::Digit9,
        _ => panic!("no key marked {cap}"),
    };
    (Key::Character(cap.into()), PhysicalKey::Code(code))
}

/// The text the press types: the character, its capital with Shift; a symbol with Option (what matters is that there is one).
fn text(cap: &str, bare: &Key, mods: ModifiersState) -> Option<String> {
    if mods.super_key() || mods.control_key() {
        return matches!(bare, Key::Character(_)).then(|| cap.to_string());
    }
    match bare {
        Key::Character(_) if mods.alt_key() => Some("\u{ab}".into()),
        Key::Character(_) if mods.shift_key() => Some(cap.to_uppercase()),
        Key::Character(_) => Some(cap.to_string()),
        Key::Named(NamedKey::Space) => Some(" ".into()),
        Key::Named(NamedKey::Backspace) => Some("\u{8}".into()),
        _ => None,
    }
}

/// What the press of the key marked `cap` hands the app: the key, the text it types and the modifiers.
pub(super) fn pressed(cap: &str, mods: ModifiersState) -> Option<(InputKey, Option<String>, InputModifiers)> {
    let (bare, physical) = german(cap);
    let stroke = Stroke { text: text(cap, &bare, mods), bare, physical };
    let held = modifiers_for(Platform::Mac, mods);
    window_keys::press(Platform::Mac, &stroke, held, false, sq_os::keyboard::active().as_deref())
}

/// Runs `f` as the Mac with a German keyboard.
pub(super) fn on_a_german_mac<R>(f: impl FnOnce() -> R) -> R {
    Platform::with_override(Platform::Mac, || sq_os::keyboard::with_override(ActiveKeyboard::from_id("de"), f))
}

/// A root with the demo project (two clips that touch at 10 s, both selected, the playhead at 3 s), the Mac's keys and the
/// folder it lives in.
pub(super) struct Desk {
    pub root: AppRoot,
    pub rig: Rig,
    dir: std::path::PathBuf,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Desk {
    pub(super) fn new() -> Desk {
        Self::with_map(CommandMap::sq_default_for(Platform::Mac))
    }

    pub(super) fn with_map(map: CommandMap) -> Desk {
        let dir = crate::test_rig::unique_dir("sq-german-keys");
        std::fs::create_dir_all(&dir).expect("dir");
        let mut root = crate::standard_root_with_source(
            &dir,
            Arc::new(sq_runtime::FakeClock::new()),
            DrawTheme::default(),
            crate::MonitorPicture::default(),
            Box::new(sq_editor_session::StubProgramEngine::new()),
            crate::MonitorPicture::default(),
        )
        .expect("root");
        let mut rig = Rig::new(demo_session(Scenario::Plain));
        {
            let shell = root.shell.shell();
            shell.platform = Platform::Mac;
            shell.mac_keys = true;
            shell.map = map.clone();
        }
        root.header.set_command_map(map.clone());
        root.tools.set_command_map(map.clone());
        root.timeline.set_command_map(map);
        root.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut rig.cx());
        root.sync(&rig.session);
        let mut d = Desk { root, rig, dir };
        d.focus(PanelID::Timeline);
        send(&mut d.root, &mut d.rig, InputEvent::MouseMoved { x: 700.0, y: 450.0 });
        d
    }

    /// `p` in front with the keyboard, as a click into it leaves it.
    pub(super) fn focus(&mut self, p: PanelID) {
        self.root.dock.show(p);
        self.root.dock.set_focused(Some(p));
        self.root.shell.shell().focus = Some(p);
        self.settle();
    }

    /// The frames after an event: the panels' answers and what they queued.
    pub(super) fn settle(&mut self) {
        for _ in 0..2 {
            frame(&mut self.root, &mut self.rig);
            self.root.answer(&mut self.rig.cx());
        }
        self.root.sync(&self.rig.session);
    }

    fn down(&mut self, cap: &str, mods: ModifiersState, repeat: bool) -> bool {
        let Some((key, typed, modifiers)) = pressed(cap, mods) else {
            return false;
        };
        self.rig.ui.key_repeat = repeat;
        self.rig.ui.typed_text = typed;
        let taken = send(&mut self.root, &mut self.rig, InputEvent::KeyDown { key, modifiers });
        self.rig.ui.typed_text = None;
        self.rig.ui.key_repeat = false;
        self.settle();
        taken
    }

    fn up(&mut self, cap: &str, mods: ModifiersState) {
        let (bare, physical) = german(cap);
        let stroke = Stroke { text: None, bare, physical };
        let held = modifiers_for(Platform::Mac, mods);
        if let Some((key, _)) =
            window_keys::stroke_key(Platform::Mac, &stroke, held, sq_os::keyboard::active().as_deref())
        {
            self.root.key_up(key, &mut self.rig.cx());
        }
        self.settle();
    }

    /// Presses the key marked `cap` once and lets it go. True when something took the press.
    pub(super) fn press(&mut self, cap: &str, mods: ModifiersState) -> bool {
        let taken = self.down(cap, mods, false);
        self.up(cap, mods);
        taken
    }

    /// What the app gets when macOS commits composed text (an accent after its dead key, the emoji picker): a key of no
    /// binding that carries the text, as `ime_event` of the app sends it.
    pub(super) fn commit(&mut self, text: &str) -> bool {
        self.rig.ui.typed_text = Some(text.to_string());
        let key = InputKey::Character('\0');
        let taken = send(&mut self.root, &mut self.rig, InputEvent::KeyDown { key, modifiers: InputModifiers::NONE });
        self.rig.ui.typed_text = None;
        self.settle();
        taken
    }

    pub(super) fn project(&self) -> String {
        serde_json::to_string(self.rig.session.project()).expect("project")
    }

    /// (start, end) of the clips of the first video track in seconds.
    pub(super) fn video(&self) -> Vec<(f64, f64)> {
        let t = self.rig.session.active_timeline().expect("sequence");
        let v = t.tracks.iter().find(|k| k.kind == sq_core_model::TrackKind::Video).expect("video track");
        v.clips().iter().map(|c| (secs(c.start), secs(c.timeline().end()))).collect()
    }
}

/// `t` in seconds.
pub(super) fn secs(t: sq_core_time::Time) -> f64 {
    t.value() as f64 / t.timescale() as f64
}

impl Desk {
    /// Lays out and draws the window once, as the app does between two events: a field that types shows its caret.
    pub(super) fn draw(&mut self) {
        self.rig.ui.requests.caret = None;
        self.root.sync(&self.rig.session);
        self.root.layout(CGRect::new(0.0, 0.0, 1400.0, 900.0), &mut self.rig.cx());
        let mut c = Canvas::with_size(1400.0, 900.0, None, 1.0);
        self.root.draw(&mut c, &DrawTheme::default(), &mut self.rig.cx());
    }

    /// Whether a field that types text is open.
    pub(super) fn types(&mut self) -> bool {
        self.draw();
        self.rig.ui.requests.caret.is_some()
    }

    pub(super) fn click(&mut self, x: f32, y: f32) {
        super::menu_click_tests::click(&mut self.root, &mut self.rig, CGPoint::new(f64::from(x), f64::from(y)));
        self.settle();
    }

    /// Controls has the keyboard and the header of an effect on the first clip is selected.
    pub(super) fn pick_an_effect(&mut self) {
        let clip = super::disabled_commands_tests::clip_ids(&self.rig.session)[0];
        super::disabled_commands_tests::pick(&mut self.rig.session, &[clip]);
        let kind = sq_core_model::ClipEffect::SHAKE_KIND;
        assert!(self.rig.session.add_effect(kind, &std::collections::BTreeSet::from([clip])));
        self.focus(PanelID::EffectControls);
        let id = self.effect_ids()[0];
        let section = sq_editor_session::EffectSection::Effect { id, kind: kind.to_string() };
        self.root.inspector.controls().model.select_effect_header(&section);
        self.settle();
    }

    /// The effects of the first clip.
    pub(super) fn effect_ids(&self) -> Vec<sq_core_time::Id> {
        let t = self.rig.session.active_timeline().expect("sequence");
        let first = super::disabled_commands_tests::clip_ids(&self.rig.session)[0];
        let c = t.tracks.iter().flat_map(|k| k.clips()).find(|c| c.id == first).expect("clip");
        c.effects.iter().map(|e| e.id).collect()
    }

    /// A click left something open or moved the desk's clips: the next look starts from a fresh desk.
    pub(super) fn is_disturbed(&mut self, panel: PanelID) -> bool {
        let flows = self.rig.events.iter().any(|e| matches!(e, sq_app_shell::AppEvent::Flow(_)));
        flows
            || self.root.any_popover()
            || self.root.shell.shell().dialog().is_some()
            || self.rig.session.undo_name() != Some("Overwrite")
            || self.root.shell.shell().focus != Some(panel)
    }

    /// What a cutting key can change: the cut itself, what is selected, the playhead, the snapping, the zoom, a dialog.
    pub(super) fn cut(&mut self) -> Vec<(&'static str, String)> {
        let panel = &mut self.root.timeline.inner().panel;
        panel.settle_zoom_animation();
        let zoom = format!("{:.3}", panel.geometry.points_per_second);
        let snapping = panel.tool_state().snapping.to_string();
        let tool = format!("{:?}", panel.tool_state().tool);
        // A command that opens a dialog asks the app for it.
        let flows: Vec<_> = self.rig.events.iter().filter(|e| matches!(e, sq_app_shell::AppEvent::Flow(_))).collect();
        let flows = format!("{flows:?}");
        let t = self.rig.session.active_timeline().expect("sequence");
        let clips: Vec<_> = t.tracks.iter().flat_map(|k| k.clips()).collect();
        let clips = serde_json::to_string(&clips).expect("clips");
        vec![
            ("clips", clips),
            ("selection", format!("{:?}", self.rig.session.selection())),
            ("playhead", format!("{:?}", self.rig.session.playhead())),
            ("snapping", snapping),
            ("zoom", zoom),
            ("tool", tool),
            ("dialog", flows),
            ("undo", format!("{:?}", self.rig.session.undo_name())),
        ]
    }
}
