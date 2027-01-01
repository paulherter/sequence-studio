//! The German Mac keyboard. The key map names keys by their US cap (`[`, `;`, `` ` ``), and six of those caps do not exist on
//! a German keyboard. Premiere ships a German set that moves the commands to keys that do; the same moves are made here, once,
//! as a translation of the key press, so a key the user rebinds moves along with it and every label can name the real key:
//!
//! | press | stands for | default command |
//! |---|---|---|
//! | Ü (and ^) | `` ` `` | Maximize Panel |
//! | Ö / Ä | `[` / `]` | Audio Gain down / up |
//! | < | `/` | Mark Selection |
//! | Cmd+´ | `;` | Lift |
//! | Ctrl+Ä | `'` | Extract |
//!
//! Every other key follows the rule of [`crate::layout_keys`] (`+` and `-` zoom, `#` is `\`, Shift+7 is `/`).

use crate::command_map::CommandMap;
use crate::key_binding::{Key, KeyBinding, KeyModifiers as M};
use crate::layout_keys;
use sq_os::keyboard::ActiveKeyboard;

/// Presses whose modifiers change with the key: they reach the key map as pressed and are translated there ([`chord`]).
const CHORDS: [(char, M, char); 2] = [('´', M::COMMAND, ';'), ('ä', M::CONTROL, '\'')];

/// The keys that stand for another key with the modifiers held.
fn moved(cap: char, m: M) -> Option<char> {
    match cap {
        'ü' | '^' => Some('`'),
        'ö' => Some('['),
        'ä' => Some(']'),
        '<' if m == M::EMPTY => Some('/'),
        _ => None,
    }
}

/// The binding a chord that arrives as pressed stands for: Cmd+´ is `;`, Ctrl+Ä is `'`.
pub fn chord(b: &KeyBinding) -> Option<KeyBinding> {
    let (_, _, to) = CHORDS.iter().find(|(c, m, _)| b.key == Key::Char(*c) && b.modifiers == *m)?;
    Some(KeyBinding::new(Key::Char(*to), M::EMPTY))
}

/// The character a press hands the app and whether Shift stays held. `cap`: what the key types without modifiers, `shifted`:
/// what it types with Shift, `position`: its US cap.
pub fn press(
    cap: Option<char>,
    shifted: Option<char>,
    position: Option<char>,
    m: M,
    map: &CommandMap,
) -> Option<(char, bool)> {
    let shift = m.contains(M::SHIFT);
    if let Some(c) = cap {
        if CHORDS.iter().any(|(k, mods, _)| *k == c && *mods == m) {
            return Some((c, false));
        }
        if let Some(to) = moved(c, m).filter(|to| map.binds(&KeyBinding::new(Key::Char(*to), m))) {
            return Some((to, shift));
        }
    }
    let rest = without_shift(m);
    let binds = |c: char, shift: bool| {
        let m = if shift { rest | M::SHIFT } else { rest };
        map.binds(&KeyBinding::new(Key::Char(layout_keys::map_char(c)), m))
    };
    layout_keys::choose(&layout_keys::chords(cap, shifted, position, shift), &binds)
}

/// The cap to press and the modifiers to hold for the binding `b`; `None` when no key of `layout` makes it. The answer is
/// checked through [`press`] and [`chord`], so a key that is shown is a key that works.
pub fn typing(b: &KeyBinding, layout: &ActiveKeyboard, map: &CommandMap) -> Option<(char, M)> {
    let Key::Char(c) = b.key else { return None };
    if let Some((cap, m, _)) = CHORDS.iter().find(|(_, _, to)| *to == c && b.modifiers == M::EMPTY) {
        return Some((*cap, *m));
    }
    // Most keys are marked with the character itself (letters, digits, `,` and `.`, `-`, and `+` for `=`).
    let caps = layout.probes.iter().map(|p| layout_keys::cap(Some(layout), p.position));
    let marked =
        caps.clone().find(|k| layout_keys::map_char(*k) == c).or_else(|| Some(c).filter(char::is_ascii_alphanumeric));
    if let Some(cap) = marked.filter(|k| moved(*k, b.modifiers).is_none()) {
        return Some((cap, b.modifiers));
    }
    let shift = b.modifiers.contains(M::SHIFT);
    let rest = without_shift(b.modifiers);
    let mut best: Option<(u8, (char, M))> = None;
    let mut offer = |cap: char, shifted: Option<char>, position: char| {
        for held in [false, true] {
            let m = if held { rest | M::SHIFT } else { rest };
            // A chord that arrives as pressed is no key of `b`.
            if CHORDS.iter().any(|(k, mods, _)| *k == cap && *mods == m) {
                continue;
            }
            let Some((k, s)) = press(Some(cap), shifted, Some(position), m, map) else { continue };
            if layout_keys::map_char(k) != c || s != shift {
                continue;
            }
            let rank = u8::from(held) * 2 + u8::from(moved(cap, m) != Some(c));
            if best.is_none_or(|(r, _)| rank < r) {
                best = Some((rank, (cap, m)));
            }
        }
    };
    for p in &layout.probes {
        offer(layout_keys::cap(Some(layout), p.position), p.shifted, p.position);
    }
    if !layout.probes.iter().any(|p| p.position == c) {
        offer(c, None, c); // the built-in table lists only the keys that differ
    }
    best.map(|(_, t)| t)
}

/// `b` as the caps of the keyboard in use: the binding to show, `None` when no key reaches it. Bindings of keys that are no
/// character, and every other keyboard than the German one, stay as they are.
pub fn shown(b: &KeyBinding, layout: Option<&ActiveKeyboard>, map: &CommandMap) -> Option<KeyBinding> {
    match layout.filter(|l| moves(b, l)) {
        Some(l) => typing(b, l, map).map(|(cap, m)| KeyBinding::new(Key::Char(cap), m)),
        None => Some(*b),
    }
}

/// Whether the key of `b` may be another one on `layout`.
pub fn moves(b: &KeyBinding, layout: &ActiveKeyboard) -> bool {
    matches!(b.key, Key::Char(_)) && layout.is_german() && !layout.probes.is_empty()
}

fn without_shift(m: M) -> M {
    [M::COMMAND, M::OPTION, M::CONTROL].into_iter().filter(|f| m.contains(*f)).fold(M::EMPTY, |acc, f| acc | f)
}
