//! The console's keyboard and mouse records into the app's [`KeyMouse`] events. Pure, so it
//! tests anywhere.

use std::time::{Duration, Instant};

use pf_console_app::platform::KeyMouse;
use pf_ps5_sys::keyboard::SceKeyboardData;
use pf_ps5_sys::mouse::{SceMouseData, BUTTON_INTERCEPTED};
use punktfunk_core::input::scroll::{ScrollEvent, ScrollPhase, ScrollSource, SCROLL_SCALE};
use punktfunk_core::input::{InputEvent, InputKind, MOUSE_MOVE_COUNTS};

/// A held key repeats after this long, then at this interval: Windows' default delay and rate.
/// The console reports no repeats of its own.
const REPEAT_AFTER: Duration = Duration::from_millis(500);
const REPEAT_EVERY: Duration = Duration::from_millis(33);
/// The usages a keyboard sends in every place when it cannot tell which keys are down.
const KEY_ERRORS: std::ops::RangeInclusive<u16> = 0x01..=0x03;
/// The left Ctrl's usage; the other seven modifiers follow it in the order of their bits.
const FIRST_MODIFIER: u16 = 0xE0;
/// The wire's button for each bit of a mouse record: left, right, middle, back, forward.
const BUTTONS: [u32; 5] = [1, 3, 2, 4, 5];
/// The wire's units in one notch of a wheel.
const NOTCH: i32 = 120 * SCROLL_SCALE as i32;

/// The wire's key for a HID keyboard usage: the Windows virtual key a US board has in its place.
pub fn vk(usage: u16) -> Option<u8> {
    let from = |first: u8, base: u16| first + (usage - base) as u8;
    Some(match usage {
        0x04..=0x1D => from(b'A', 0x04),
        0x1E..=0x26 => from(b'1', 0x1E),
        0x27 => b'0',
        0x28 => 0x0D,                    // Enter
        0x29 => 0x1B,                    // Escape
        0x2A => 0x08,                    // Backspace
        0x2B => 0x09,                    // Tab
        0x2C => 0x20,                    // Space
        0x2D => 0xBD,                    // -
        0x2E => 0xBB,                    // =
        0x2F => 0xDB,                    // [
        0x30 => 0xDD,                    // ]
        0x31 | 0x32 => 0xDC,             // \, and the key left of Enter on an ISO board
        0x33 => 0xBA,                    // ;
        0x34 => 0xDE,                    // '
        0x35 => 0xC0,                    // `
        0x36 => 0xBC,                    // ,
        0x37 => 0xBE,                    // .
        0x38 => 0xBF,                    // /
        0x39 => 0x14,                    // Caps Lock
        0x3A..=0x45 => from(0x70, 0x3A), // F1 to F12
        0x46 => 0x2C,                    // Print Screen
        0x47 => 0x91,                    // Scroll Lock
        0x48 => 0x13,                    // Pause
        0x49 => 0x2D,                    // Insert
        0x4A => 0x24,                    // Home
        0x4B => 0x21,                    // Page Up
        0x4C => 0x2E,                    // Delete
        0x4D => 0x23,                    // End
        0x4E => 0x22,                    // Page Down
        0x4F => 0x27,                    // Right
        0x50 => 0x25,                    // Left
        0x51 => 0x28,                    // Down
        0x52 => 0x26,                    // Up
        0x53 => 0x90,                    // Num Lock
        0x54 => 0x6F,                    // keypad /
        0x55 => 0x6A,                    // keypad *
        0x56 => 0x6D,                    // keypad -
        0x57 => 0x6B,                    // keypad +
        0x58 => 0x6C,                    // keypad Enter, which the host tells from Enter by this code
        0x59..=0x61 => from(0x61, 0x59), // keypad 1 to 9
        0x62 => 0x60,                    // keypad 0
        0x63 => 0x6E,                    // keypad .
        0x64 => 0xE2,                    // the key left of Z on an ISO board
        0x65 => 0x5D,                    // Menu
        0x68..=0x73 => from(0x7C, 0x68), // F13 to F24
        0x85 => 0xC2,                    // ABNT2 keypad .
        0x87 => 0xC1,                    // JIS ro
        0x88 => 0xF2,                    // JIS katakana/hiragana
        0x89 => 0xE1,                    // JIS yen
        0x8A => 0x1C,                    // JIS henkan
        0x8B => 0x1D,                    // JIS muhenkan
        0x90 => 0x15,                    // Korean Hangul/English
        0x91 => 0x19,                    // Korean Hanja
        0xE0 => 0xA2,                    // left Ctrl
        0xE1 => 0xA0,                    // left Shift
        0xE2 => 0xA4,                    // left Alt
        0xE3 => 0x5B,                    // left Windows
        0xE4 => 0xA3,                    // right Ctrl
        0xE5 => 0xA1,                    // right Shift
        0xE6 => 0xA5,                    // right Alt
        0xE7 => 0x5C,                    // right Windows
        _ => return None,
    })
}

/// Whether holding the key types it again: not a modifier, nor a lock.
fn repeats(vk: u8) -> bool {
    !matches!(vk, 0xA0..=0xA5 | 0x5B | 0x5C | 0x14 | 0x90 | 0x91)
}

/// One keyboard: the keys down at its last record, and the newest one's next repeat.
#[derive(Default)]
pub struct Keys {
    held: Vec<u8>,
    repeat: Option<(u8, Instant)>,
}

impl Keys {
    /// One record. A keyboard that is unplugged, or that the system has taken, holds nothing.
    pub fn record(&mut self, data: &SceKeyboardData, now: Instant, out: &mut Vec<KeyMouse>) {
        let mut held = Vec::new();
        if data.connected != 0 && data.intercepted == 0 {
            let keys = &data.keys[..data.length.clamp(0, data.keys.len() as i32) as usize];
            if keys.iter().any(|key| KEY_ERRORS.contains(key)) {
                return;
            }
            // Modifiers first: Ctrl and C in one record reach the host as Ctrl+C.
            let modifiers = (0..8)
                .filter(|bit| data.modifiers & (1 << bit) != 0)
                .map(|bit| FIRST_MODIFIER + bit);
            held.extend(modifiers.chain(keys.iter().copied()).filter_map(vk));
        }
        self.hold(held, now, out);
    }

    /// Lets go of every key: the keyboard is gone.
    pub fn let_go(&mut self, out: &mut Vec<KeyMouse>) {
        self.hold(Vec::new(), Instant::now(), out);
    }

    fn hold(&mut self, held: Vec<u8>, now: Instant, out: &mut Vec<KeyMouse>) {
        let key = |vk, down| KeyMouse::Key {
            vk,
            down,
            repeat: false,
        };
        let was = std::mem::replace(&mut self.held, held);
        out.extend(
            was.iter()
                .filter(|vk| !self.held.contains(vk))
                .map(|&vk| key(vk, false)),
        );
        self.repeat = self.repeat.filter(|(vk, _)| self.held.contains(vk));
        for &vk in self.held.iter().filter(|vk| !was.contains(vk)) {
            out.push(key(vk, true));
            if repeats(vk) {
                self.repeat = Some((vk, now + REPEAT_AFTER));
            }
        }
    }

    /// The repeat of the key pressed last, once it is due.
    pub fn repeat(&mut self, now: Instant, out: &mut Vec<KeyMouse>) {
        if let Some((vk, due)) = self.repeat.as_mut().filter(|(_, due)| now >= *due) {
            out.push(KeyMouse::Key {
                vk: *vk,
                down: true,
                repeat: true,
            });
            *due = now + REPEAT_EVERY;
        }
    }
}

fn event(kind: InputKind, code: u32, (x, y): (i32, i32), flags: u32) -> KeyMouse {
    KeyMouse::Mouse(InputEvent {
        kind,
        _pad: [0; 3],
        code,
        x,
        y,
        flags,
    })
}

/// The mouse's buttons at its last record.
#[derive(Default)]
pub struct Mouse {
    buttons: u32,
}

impl Mouse {
    /// The records of one read, oldest first. Movement adds up to the next click or notch, which
    /// then lands where the pointer is.
    pub fn records(&mut self, records: &[SceMouseData], out: &mut Vec<KeyMouse>) {
        let mut moved = (0, 0);
        let mut flush = |moved: &mut (i32, i32), out: &mut Vec<KeyMouse>| {
            let by = std::mem::take(moved);
            if by != (0, 0) {
                out.push(event(InputKind::MouseMove, 0, by, MOUSE_MOVE_COUNTS));
            }
        };
        for record in records {
            let on = record.connected != 0 && record.buttons & BUTTON_INTERCEPTED == 0;
            let (record, buttons) = match on {
                true => (*record, record.buttons),
                false => (SceMouseData::default(), 0),
            };
            moved.0 += record.x;
            moved.1 += record.y;
            let changed = buttons ^ std::mem::replace(&mut self.buttons, buttons);
            for (bit, code) in BUTTONS.into_iter().enumerate() {
                if changed & (1 << bit) != 0 {
                    flush(&mut moved, out);
                    let kind = match buttons & (1 << bit) {
                        0 => InputKind::MouseButtonUp,
                        _ => InputKind::MouseButtonDown,
                    };
                    out.push(event(kind, code, (0, 0), 0));
                }
            }
            for (axis, notches) in [(0, record.wheel), (1, record.tilt)] {
                if notches != 0 {
                    flush(&mut moved, out);
                    let scroll = ScrollEvent {
                        source: ScrollSource::Wheel,
                        phase: ScrollPhase::None,
                        axis,
                        delta: notches.saturating_mul(NOTCH),
                        axis_units: false,
                    };
                    out.push(KeyMouse::Mouse(scroll.to_event()));
                }
            }
        }
        flush(&mut moved, out);
    }

    /// Lets go of every button: the mouse is gone.
    pub fn let_go(&mut self, out: &mut Vec<KeyMouse>) {
        self.records(&[SceMouseData::default()], out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(modifiers: u32, keys: &[u16]) -> SceKeyboardData {
        let mut data = SceKeyboardData {
            connected: 1,
            modifiers,
            length: keys.len() as i32,
            ..SceKeyboardData::default()
        };
        data.keys[..keys.len()].copy_from_slice(keys);
        data
    }

    fn key(vk: u8, down: bool) -> KeyMouse {
        KeyMouse::Key {
            vk,
            down,
            repeat: false,
        }
    }

    fn step(keys: &mut Keys, data: &SceKeyboardData, now: Instant) -> Vec<KeyMouse> {
        let mut out = Vec::new();
        keys.record(data, now, &mut out);
        out
    }

    #[test]
    fn a_usage_is_the_key_in_its_place() {
        for (usage, want) in [
            (0x04, b'A'),
            (0x1D, b'Z'),
            (0x1E, b'1'),
            (0x27, b'0'),
            (0x3A, 0x70),
            (0x45, 0x7B),
            (0x52, 0x26),
            (0x59, 0x61),
            (0x61, 0x69),
            (0x73, 0x87),
            (0xE7, 0x5C),
        ] {
            assert_eq!(vk(usage), Some(want), "usage {usage:#x}");
        }
        assert_eq!(vk(0), None);
    }

    /// Ctrl and C in one record press in that order, and each lets go once.
    #[test]
    fn a_record_presses_what_is_new_and_releases_what_is_gone() {
        let (mut keys, now) = (Keys::default(), Instant::now());
        let both = board(1, &[0x06]);
        assert_eq!(step(&mut keys, &both, now), [key(0xA2, true), key(b'C', true)]);
        assert_eq!(step(&mut keys, &both, now), []);
        assert_eq!(step(&mut keys, &board(1, &[]), now), [key(b'C', false)]);
        assert_eq!(step(&mut keys, &board(0, &[]), now), [key(0xA2, false)]);
    }

    /// The console's menu takes the keyboard, or it is unplugged: nothing stays pressed. A record
    /// of errors in place of keys says nothing about them.
    #[test]
    fn a_keyboard_out_of_reach_holds_nothing() {
        let (mut keys, now) = (Keys::default(), Instant::now());
        let held = board(0, &[0x04]);
        let taken = SceKeyboardData { intercepted: 1, ..held };
        let gone = SceKeyboardData { connected: 0, ..held };
        for lost in [taken, gone] {
            assert_eq!(step(&mut keys, &held, now), [key(b'A', true)]);
            assert_eq!(step(&mut keys, &board(0, &[1; 6]), now), []);
            assert_eq!(step(&mut keys, &lost, now), [key(b'A', false)]);
        }
    }

    /// The key pressed last repeats while it is held; a modifier pressed after it does not take
    /// its place.
    #[test]
    fn a_held_key_repeats() {
        let (mut keys, t0) = (Keys::default(), Instant::now());
        let mut out = Vec::new();
        step(&mut keys, &board(0, &[0x51]), t0);
        step(&mut keys, &board(2, &[0x51]), t0);
        keys.repeat(t0 + REPEAT_AFTER - Duration::from_millis(1), &mut out);
        assert_eq!(out, []);
        let again = KeyMouse::Key {
            vk: 0x28,
            down: true,
            repeat: true,
        };
        keys.repeat(t0 + REPEAT_AFTER, &mut out);
        keys.repeat(t0 + REPEAT_AFTER, &mut out);
        assert_eq!(out, [again]);
        keys.repeat(t0 + REPEAT_AFTER + REPEAT_EVERY, &mut out);
        assert_eq!(out, [again, again]);
        step(&mut keys, &board(2, &[]), t0);
        keys.repeat(t0 + REPEAT_AFTER * 9, &mut out);
        assert_eq!(out.len(), 2);
    }

    /// The moves before a click go out ahead of it, the ones after behind it, and a notch is the
    /// wire's 120, up and right positive.
    #[test]
    fn a_mouse_moves_clicks_and_scrolls_in_order() {
        let record = |x, y, buttons, wheel| SceMouseData {
            connected: 1,
            x,
            y,
            buttons,
            wheel,
            ..SceMouseData::default()
        };
        let (mut mouse, mut out) = (Mouse::default(), Vec::new());
        mouse.records(
            &[
                record(3, 1, 0, 0),
                record(2, -4, 0, 0),
                record(1, 0, 2, 0),
                record(0, 0, 0, 1),
            ],
            &mut out,
        );
        mouse.records(&[record(7, 7, 1, 0)], &mut out);
        let sent: Vec<_> = (out.iter())
            .map(|ev| match ev {
                KeyMouse::Mouse(ev) => (ev.kind, ev.code, ev.x, ev.y),
                other => panic!("{other:?}"),
            })
            .collect();
        let want = [
            (InputKind::MouseMove, 0, 6, -3),
            (InputKind::MouseButtonDown, 3, 0, 0),
            (InputKind::MouseButtonUp, 3, 0, 0),
            (InputKind::Scroll, 0, 120 * 256, 0),
            (InputKind::MouseMove, 0, 7, 7),
            (InputKind::MouseButtonDown, 1, 0, 0),
        ];
        assert_eq!(sent, want);
    }

    /// The console's menu takes the mouse: its movement stays home, and its button comes up.
    #[test]
    fn a_mouse_the_system_has_holds_nothing() {
        let (mut mouse, mut out) = (Mouse::default(), Vec::new());
        let held = SceMouseData {
            connected: 1,
            buttons: 1,
            ..SceMouseData::default()
        };
        mouse.records(&[held], &mut out);
        out.clear();
        let taken = SceMouseData {
            x: 5,
            buttons: 1 | BUTTON_INTERCEPTED,
            ..held
        };
        mouse.records(&[taken], &mut out);
        assert!(matches!(out[..], [KeyMouse::Mouse(ev)] if ev.kind == InputKind::MouseButtonUp));
    }
}
