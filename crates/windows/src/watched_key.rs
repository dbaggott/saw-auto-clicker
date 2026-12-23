//! The key that auto-clicks: which keyboard events are its own, and whether
//! its modifiers are held.

use std::sync::atomic::{AtomicU32, Ordering};

use saw_core::{Direction, Hotkey, Modifiers};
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

/// The scan code of the Left Ctrl that Windows adds to each AltGr press and
/// release, on layouts that have AltGr. Observed, not documented.
const ALTGR_CTRL: u16 = 0x21D;

pub(crate) struct WatchedKey {
    key: VIRTUAL_KEY,
    modifiers: Modifiers,
}

impl WatchedKey {
    pub(crate) fn new(hotkey: Hotkey) -> WatchedKey {
        WatchedKey {
            key: virtual_key(hotkey.key),
            modifiers: hotkey.modifiers,
        }
    }

    /// What an event of `key`, from the physical key `scan`, means. `pressed`
    /// is the physical key the last press came from, whose release counts
    /// whatever its virtual key: Shift pressed meanwhile turns a numpad digit
    /// into a navigation key.
    pub(crate) fn sees(
        &self,
        key: VIRTUAL_KEY,
        scan: ScanCode,
        pressed: ScanCode,
        direction: Direction,
    ) -> Option<Seen> {
        if key == self.key {
            return (scan.code != ALTGR_CTRL).then_some(Seen::Key(direction));
        }
        if scan == pressed && scan.code != 0 && direction == Direction::Up {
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

    #[test]
    fn only_the_key_and_the_release_of_its_modifiers_are_seen() {
        let watched = WatchedKey::new(Hotkey {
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
                watched.sees(key, scan(1), scan(2), direction),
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

    #[test]
    fn a_numpad_digit_released_under_shift_is_still_released() {
        let watched = alone(Key::Code(VK_NUMPAD7.0 as u8));
        let numpad_7 = scan(0x47);
        assert_eq!(
            watched.sees(VK_HOME, numpad_7, numpad_7, Up),
            Some(Seen::Key(Up))
        );
        let home = ScanCode {
            extended: true,
            ..numpad_7
        };
        assert_eq!(watched.sees(VK_HOME, home, numpad_7, Up), None);
        assert_eq!(watched.sees(VK_HOME, numpad_7, numpad_7, Down), None);
    }

    #[test]
    fn the_ctrl_that_altgr_adds_is_not_left_ctrl() {
        let watched = alone(Key::LeftCtrl);
        for direction in [Down, Up] {
            assert_eq!(
                watched.sees(VK_LCONTROL, scan(ALTGR_CTRL), scan(0x1D), direction),
                None
            );
            assert_eq!(
                watched.sees(VK_LCONTROL, scan(0x1D), scan(0x1D), direction),
                Some(Seen::Key(direction))
            );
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
