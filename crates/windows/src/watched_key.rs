//! The key that auto-clicks: which keyboard events are its own, and whether
//! its modifiers are held.

use std::sync::atomic::{AtomicU32, Ordering};

use saw_core::{Direction, Hotkey, Modifiers, Source};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};

use crate::hotkey::virtual_key;

/// What a keyboard event means to the watched key. Every other key's events
/// mean nothing to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    Key(Direction),
    /// One of the two keys for a modifier the key needs was released. The
    /// modifier is still held if `twin`, the other one, is down.
    ModifierUp {
        twin: VIRTUAL_KEY,
    },
}

/// Marks the scan code of an event Windows makes up: the Left Ctrl it adds to
/// AltGr, and the Shifts it adds around a numpad key pressed under Shift. As
/// AutoHotkey's source has it; Microsoft doesn't document it.
const MADE_UP: u16 = 0x200;

pub(crate) struct WatchedKey {
    key: VIRTUAL_KEY,
    modifiers: Modifiers,
    /// The physical key held down as the watched key, if one is.
    hold: Option<ScanCode>,
}

impl WatchedKey {
    pub(crate) fn new(hotkey: Hotkey) -> WatchedKey {
        WatchedKey {
            key: virtual_key(hotkey.key),
            modifiers: hotkey.modifiers,
            hold: None,
        }
    }

    /// What an event of `key`, from the physical key `scan`, means. The key
    /// that started a hold ends it whatever its virtual key by then: Shift
    /// pressed meanwhile turns a numpad digit into a navigation key.
    pub(crate) fn sees(
        &mut self,
        key: VIRTUAL_KEY,
        scan: ScanCode,
        source: Source,
        direction: Direction,
    ) -> Option<Seen> {
        let physical = source == Source::Physical;
        if key == self.key {
            if physical && scan.code & MADE_UP != 0 {
                return None;
            }
            if physical {
                self.hold = (direction == Direction::Down).then_some(scan);
            }
            return Some(Seen::Key(direction));
        }
        if physical && direction == Direction::Up && self.hold == Some(scan) {
            self.hold = None;
            return Some(Seen::Key(direction));
        }
        let m = self.modifiers;
        let (needed, twin) = match key {
            VK_LCONTROL => (m.ctrl, VK_RCONTROL),
            VK_RCONTROL => (m.ctrl, VK_LCONTROL),
            VK_LMENU => (m.alt, VK_RMENU),
            VK_RMENU => (m.alt, VK_LMENU),
            VK_LSHIFT => (m.shift, VK_RSHIFT),
            VK_RSHIFT => (m.shift, VK_LSHIFT),
            VK_LWIN => (m.meta, VK_RWIN),
            VK_RWIN => (m.meta, VK_LWIN),
            _ => return None,
        };
        (needed && direction == Direction::Up).then_some(Seen::ModifierUp { twin })
    }

    pub(crate) fn modifiers_held(&self) -> bool {
        let m = self.modifiers;
        (!m.ctrl || held(VK_CONTROL))
            && (!m.alt || held(VK_MENU))
            && (!m.shift || held(VK_SHIFT))
            && (!m.meta || held(VK_LWIN) || held(VK_RWIN))
    }
}

/// Whether `key` is down, as of the event before the one a hook is handling.
pub(crate) fn held(key: VIRTUAL_KEY) -> bool {
    // The sign bit is set while the key is down.
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

/// Which physical key was pressed, as the keyboard reported it. Games often
/// read this rather than the virtual key, so injections repeat it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanCode {
    pub(crate) code: u16,
    pub(crate) extended: bool,
}

/// The scan code of the watched key's last physical press, written by the hook
/// thread and read by the scheduler. The hook thread writes it before it
/// queues the press, so a burst always reads its own press's.
#[derive(Default)]
pub(crate) struct PressedScanCode(AtomicU32);

const EXTENDED: u32 = 1 << 16;

impl PressedScanCode {
    pub(crate) fn set(&self, scan: ScanCode) {
        let extended = if scan.extended { EXTENDED } else { 0 };
        self.0
            .store(u32::from(scan.code) | extended, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> ScanCode {
        let packed = self.0.load(Ordering::Relaxed);
        ScanCode {
            code: packed as u16,
            extended: packed & EXTENDED != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use saw_core::Key;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_E, VK_F, VK_HOME, VK_NUMPAD7};

    use super::*;
    use Direction::{Down, Up};
    use Source::{Physical, Tagged};

    #[test]
    fn only_the_key_and_the_release_of_its_modifiers_are_seen() {
        let mut watched = WatchedKey::new(Hotkey {
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            key: Key::E,
        });
        for (key, direction, seen) in [
            (VK_E, Down, Some(Seen::Key(Down))),
            (VK_E, Up, Some(Seen::Key(Up))),
            (VK_LSHIFT, Up, Some(Seen::ModifierUp { twin: VK_RSHIFT })),
            (VK_RSHIFT, Up, Some(Seen::ModifierUp { twin: VK_LSHIFT })),
            (VK_LSHIFT, Down, None),
            (VK_LCONTROL, Up, None),
            (VK_F, Down, None),
            (VK_F, Up, None),
        ] {
            assert_eq!(
                watched.sees(key, scan(1), Physical, direction),
                seen,
                "{key:?} {direction:?}"
            );
        }
    }

    fn scan(code: u16) -> ScanCode {
        ScanCode {
            code,
            extended: false,
        }
    }

    fn alone(key: Key) -> WatchedKey {
        WatchedKey::new(Hotkey {
            modifiers: Modifiers::default(),
            key,
        })
    }

    const NUMPAD_7: ScanCode = ScanCode {
        code: 0x47,
        extended: false,
    };

    #[test]
    fn a_numpad_digit_released_under_shift_is_still_released() {
        let mut watched = alone(Key::Code(VK_NUMPAD7.0 as u8));
        watched.sees(VK_NUMPAD7, NUMPAD_7, Physical, Down);
        let home = ScanCode {
            extended: true,
            ..NUMPAD_7
        };
        assert_eq!(watched.sees(VK_HOME, home, Physical, Up), None);
        assert_eq!(watched.sees(VK_HOME, NUMPAD_7, Physical, Down), None);
        // The app's own presses don't end the hold.
        watched.sees(VK_NUMPAD7, NUMPAD_7, Tagged, Up);
        assert_eq!(
            watched.sees(VK_HOME, NUMPAD_7, Physical, Up),
            Some(Seen::Key(Up))
        );
    }

    #[test]
    fn with_nothing_held_another_keys_release_is_its_own() {
        let mut watched = alone(Key::Code(VK_NUMPAD7.0 as u8));
        assert_eq!(watched.sees(VK_HOME, NUMPAD_7, Physical, Up), None);
        watched.sees(VK_NUMPAD7, NUMPAD_7, Physical, Down);
        watched.sees(VK_NUMPAD7, NUMPAD_7, Physical, Up);
        assert_eq!(watched.sees(VK_HOME, NUMPAD_7, Physical, Up), None);
    }

    #[test]
    fn made_up_modifiers_are_not_the_key() {
        for (key, vk, code) in [
            (Key::LeftCtrl, VK_LCONTROL, 0x1D),
            (Key::LeftShift, VK_LSHIFT, 0x2A),
            (Key::RightShift, VK_RSHIFT, 0x36),
        ] {
            let mut watched = alone(key);
            for direction in [Down, Up] {
                let made_up = scan(code | MADE_UP);
                assert_eq!(watched.sees(vk, made_up, Physical, direction), None);
                assert_eq!(
                    watched.sees(vk, scan(code), Physical, direction),
                    Some(Seen::Key(direction))
                );
            }
        }
    }

    #[test]
    fn a_scan_code_reads_back_as_written() {
        let pressed = PressedScanCode::default();
        for extended in [true, false] {
            let scan = ScanCode {
                code: 0x48,
                extended,
            };
            pressed.set(scan);
            assert_eq!(pressed.get(), scan);
        }
    }
}
