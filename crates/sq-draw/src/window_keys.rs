//! From a key press of a window (winit) to the draw UI's key: the one rule for every system, so a test can press the very
//! keys a keyboard sends and follow them to the command.

use crate::{InputKey, InputModifiers};
use sq_os::Platform;
use sq_os::keyboard::ActiveKeyboard;
use sq_uikit::layout_keys;
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

/// What the window knows about one key press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stroke {
    /// The layout's key without any modifier (`key_without_modifiers`).
    pub bare: Key,
    /// The key's place on the keyboard.
    pub physical: PhysicalKey,
    /// What the press types, with the modifiers held.
    pub text: Option<String>,
}

/// The key of `s` and whether Shift stays a modifier of it: the layout's character without modifiers, or the US key
/// position when the character is no key of the map. Windows and Linux match by the rule of `sq_uikit::layout_keys` (a
/// character Shift types on the key, German Shift+7 = `/`, counts as that character, Shift used up); the Mac keeps the
/// plain rule of [`resolve_key`], a German Mac follows `sq_uikit::german_mac`. `held` are the modifiers held, as `pointer::modifiers` made them.
pub fn stroke_key(
    platform: Platform,
    s: &Stroke,
    held: InputModifiers,
    layout: Option<&ActiveKeyboard>,
) -> Option<(InputKey, bool)> {
    let shift = held.contains(InputModifiers::SHIFT);
    if platform == Platform::Mac {
        let base = resolve_key(&s.bare, s.physical)?;
        return Some(match layout.filter(|l| l.is_german()) {
            Some(l) if matches!(base, InputKey::Character(_) | InputKey::Plus | InputKey::Minus) => {
                german_mac_key(s, base, held, l)
            }
            _ => (base, shift),
        });
    }
    let (ctrl, alt) = (held.contains(InputModifiers::COMMAND), held.contains(InputModifiers::OPTION));
    let binds = |c: char, s: bool| {
        sq_uikit::command_map::CommandMap::current_binds_press(
            sq_uikit::key_binding::Key::Char(layout_keys::map_char(c)),
            ctrl,
            alt,
            s,
        )
    };
    resolve_pc_key(&s.bare, s.physical, shift, layout, &binds)
}

/// The key of a press on a German Mac keyboard, by the rule of `sq_uikit::german_mac`.
fn german_mac_key(s: &Stroke, base: InputKey, held: InputModifiers, layout: &ActiveKeyboard) -> (InputKey, bool) {
    use sq_uikit::command_map::CommandMap;
    use sq_uikit::key_binding::KeyModifiers as M;
    let mods = [
        (InputModifiers::COMMAND, M::COMMAND),
        (InputModifiers::CONTROL, M::CONTROL),
        (InputModifiers::OPTION, M::OPTION),
        (InputModifiers::SHIFT, M::SHIFT),
    ];
    let mods = mods.into_iter().filter(|(i, _)| held.contains(*i)).fold(M::EMPTY, |acc, (_, m)| acc | m);
    let cap = match &s.bare {
        Key::Character(t) => t.chars().next().and_then(|c| c.to_lowercase().next()),
        _ => None,
    };
    let (position, shifted) = position_of(s.physical, Some(layout));
    CommandMap::with_current(|map| sq_uikit::german_mac::press(cap, shifted, position, mods, map))
        .map_or((base, mods.contains(M::SHIFT)), |(c, shift)| (input_key_of(c), shift))
}

/// The US cap of a key and what `layout` types on it with Shift.
fn position_of(physical: PhysicalKey, layout: Option<&ActiveKeyboard>) -> (Option<char>, Option<char>) {
    let position = match physical_key(physical) {
        Some(InputKey::Character(c)) => Some(c),
        Some(InputKey::Minus) => Some('-'),
        _ => None,
    };
    let shifted = layout.and_then(|l| l.probes.iter().find(|p| Some(p.position) == position)).and_then(|p| p.shifted);
    (position, shifted)
}

/// What a key press hands the UI: its key, the text it types and the modifiers that stay. `None`: a key the UI ignores.
pub fn press(
    platform: Platform,
    s: &Stroke,
    held: InputModifiers,
    altgr_down: bool,
    layout: Option<&ActiveKeyboard>,
) -> Option<(InputKey, Option<String>, InputModifiers)> {
    let (key, shift) = stroke_key(platform, s, held, layout)?;
    Some(press_shape(platform, key, s.text.as_deref(), with_shift(held, shift), altgr_down))
}

/// [`stroke_key`] on Windows and Linux, for a press of `shift` state; `binds` says whether the key map binds a character with
/// a Shift state and the modifiers held.
pub fn resolve_pc_key(
    logical: &Key,
    physical: PhysicalKey,
    shift: bool,
    layout: Option<&ActiveKeyboard>,
    binds: &dyn Fn(char, bool) -> bool,
) -> Option<(InputKey, bool)> {
    let base = resolve_key(logical, physical)?;
    if !matches!(base, InputKey::Character(_) | InputKey::Plus | InputKey::Minus) {
        return Some((base, shift));
    }
    let plain = match logical {
        Key::Character(s) if s.chars().count() == 1 => s.chars().next(),
        _ => None,
    };
    let (position, shifted) = position_of(physical, layout);
    let cs = layout_keys::chords(plain, shifted, position, shift);
    Some(match layout_keys::choose(&cs, binds) {
        Some((c, s)) => (input_key_of(c), s),
        None => (base, shift),
    })
}

/// The key a typed character is: `-` and `+` have their own keys in the draw UI.
fn input_key_of(c: char) -> InputKey {
    match c {
        '-' => InputKey::Minus,
        '+' => InputKey::Plus,
        c => InputKey::Character(c),
    }
}

/// `m` with Shift set or cleared.
pub fn with_shift(m: InputModifiers, shift: bool) -> InputModifiers {
    if m.contains(InputModifiers::SHIFT) == shift {
        return m;
    }
    let rest = [InputModifiers::COMMAND, InputModifiers::OPTION, InputModifiers::SECONDARY, InputModifiers::CONTROL]
        .into_iter()
        .filter(|f| m.contains(*f))
        .fold(InputModifiers::NONE, |acc, f| acc | f);
    if shift { rest | InputModifiers::SHIFT } else { rest }
}

/// `logical` is the layout's key without modifiers. Letters and digits follow the cap (Ctrl+Z is the key marked Z), the
/// mapped punctuation follows the character; every other character (German `#`, `ß`, `ü`, `ö`, `ä`, dead keys, non-Latin
/// letters) falls back to the key position, as Swift (`PhysicalKeys`, by key code) and Premiere do: the `#` key sits where
/// `\` is on a US keyboard, so it is Fit Sequence.
pub fn resolve_key(logical: &Key, physical: PhysicalKey) -> Option<InputKey> {
    match key(logical) {
        Some(InputKey::Character(c)) if c.is_ascii_alphanumeric() || layout_keys::MAPPED_PUNCTUATION.contains(c) => {
            Some(InputKey::Character(c))
        }
        Some(k @ (InputKey::Plus | InputKey::Minus)) => Some(k),
        // Tab is a key of its own; other control characters stand for the key they were typed with.
        Some(k @ InputKey::Character('\t')) if matches!(logical, Key::Named(_)) => Some(k),
        Some(InputKey::Character(c)) if c.is_control() => physical_key(physical),
        Some(k @ InputKey::Character(_)) => physical_key(physical).or(Some(k)),
        Some(k) => Some(k),
        None => match logical {
            Key::Named(_) => None,
            _ => physical_key(physical),
        },
    }
}

/// The US-layout character of a key position (Swift `PhysicalKeys`).
pub fn physical_key(p: PhysicalKey) -> Option<InputKey> {
    let PhysicalKey::Code(code) = p else { return None };
    let c = match code {
        KeyCode::Backslash => '\\',
        KeyCode::Equal => '=',
        KeyCode::Minus => '-',
        KeyCode::BracketLeft => '[',
        KeyCode::BracketRight => ']',
        KeyCode::Quote => '\'',
        KeyCode::Semicolon => ';',
        KeyCode::Comma => ',',
        KeyCode::Slash => '/',
        KeyCode::Period => '.',
        KeyCode::Backquote => '`',
        KeyCode::IntlBackslash => '<',
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        KeyCode::Digit0 => '0',
        KeyCode::Digit1 => '1',
        KeyCode::Digit2 => '2',
        KeyCode::Digit3 => '3',
        KeyCode::Digit4 => '4',
        KeyCode::Digit5 => '5',
        KeyCode::Digit6 => '6',
        KeyCode::Digit7 => '7',
        KeyCode::Digit8 => '8',
        KeyCode::Digit9 => '9',
        _ => return None,
    };
    Some(match c {
        '-' => InputKey::Minus,
        c => InputKey::Character(c),
    })
}

/// The key a press maps to (`key_without_modifiers` of the event); `None` for keys the UI ignores.
pub fn key(key: &Key) -> Option<InputKey> {
    Some(match key {
        Key::Named(n) => match n {
            NamedKey::Space => InputKey::Space,
            NamedKey::ArrowLeft => InputKey::Left,
            NamedKey::ArrowRight => InputKey::Right,
            NamedKey::ArrowUp => InputKey::Up,
            NamedKey::ArrowDown => InputKey::Down,
            NamedKey::Home => InputKey::Home,
            NamedKey::End => InputKey::End,
            NamedKey::Delete => InputKey::Delete,
            NamedKey::Backspace => InputKey::Backspace,
            NamedKey::Escape => InputKey::Escape,
            NamedKey::Enter => InputKey::Enter,
            NamedKey::PageUp => InputKey::PageUp,
            NamedKey::PageDown => InputKey::PageDown,
            NamedKey::Tab => InputKey::Character('\t'),
            NamedKey::F1 => InputKey::Function(1),
            NamedKey::F2 => InputKey::Function(2),
            NamedKey::F3 => InputKey::Function(3),
            NamedKey::F4 => InputKey::Function(4),
            NamedKey::F5 => InputKey::Function(5),
            NamedKey::F6 => InputKey::Function(6),
            NamedKey::F7 => InputKey::Function(7),
            NamedKey::F8 => InputKey::Function(8),
            NamedKey::F9 => InputKey::Function(9),
            NamedKey::F10 => InputKey::Function(10),
            NamedKey::F11 => InputKey::Function(11),
            NamedKey::F12 => InputKey::Function(12),
            _ => return None,
        },
        Key::Character(s) => match s.chars().next()? {
            '+' => InputKey::Plus,
            '-' => InputKey::Minus,
            c => InputKey::Character(c.to_lowercase().next().unwrap_or(c)),
        },
        _ => return None,
    })
}

/// The text a key press types: printable characters without the command modifier.
pub fn typed_text(text: Option<&str>, mods: InputModifiers) -> Option<String> {
    let text = text?;
    let printable = !text.is_empty() && !text.chars().any(char::is_control);
    (printable && !mods.contains(InputModifiers::COMMAND)).then(|| text.to_string())
}

/// The text of a press that AltGr made. Windows reports AltGr as Ctrl+Alt, so `\ @ { } [ ] | ~ \u{20ac}` on a German map arrive as
/// a Ctrl+Alt chord next to the key's own position (AltGr+ss looked like Ctrl+Alt+-, the interface zoom). A character the
/// press produced while AltGr (and no plain Alt) is down is text, not a chord. `None`: a real Ctrl+Alt shortcut (a plain Alt is
/// down: Quick Export Ctrl+Alt+M, Actual Size, the track targets and fades, whatever character the layout would give it)
/// or another system. Decision: AltGr counts as Ctrl+Alt.
pub fn altgr_text(platform: Platform, text: Option<&str>, mods: InputModifiers, altgr_down: bool) -> Option<String> {
    let both = InputModifiers::COMMAND | InputModifiers::OPTION;
    if platform.command_is_cmd_key() || !altgr_down || !mods.contains(both) {
        return None;
    }
    let text = text?;
    let printable = !text.is_empty() && !text.chars().any(char::is_control);
    printable.then(|| text.to_string())
}

/// The key, typed text and modifiers a key press hands the UI: an AltGr character is text for the focused field only (a key
/// of no binding, no Ctrl+Alt); every other press keeps its key and modifiers.
pub fn press_shape(
    platform: Platform,
    key: InputKey,
    text: Option<&str>,
    mods: InputModifiers,
    altgr_down: bool,
) -> (InputKey, Option<String>, InputModifiers) {
    match altgr_text(platform, text, mods, altgr_down) {
        Some(t) => {
            let shift = if mods.contains(InputModifiers::SHIFT) { InputModifiers::SHIFT } else { InputModifiers::NONE };
            (InputKey::Character('\0'), Some(t), shift)
        }
        None => (key, typed_text(text, mods), mods),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F19: Tab was dropped as a control character, so no dialog and no field ever saw it.
    #[test]
    fn tab_reaches_the_window_and_types_nothing() {
        let tab = Stroke {
            bare: Key::Named(NamedKey::Tab),
            physical: PhysicalKey::Code(KeyCode::Tab),
            text: Some("\t".into()),
        };
        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            for mods in [InputModifiers::NONE, InputModifiers::SHIFT] {
                let got = press(platform, &tab, mods, false, None);
                assert_eq!(got, Some((InputKey::Character('\t'), None, mods)), "{platform:?} {mods:?}");
            }
        }
    }
}
