//! Choosing a key by pressing it, and what to call it.

use saw_core::Key;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_END, VK_HOME, VK_INSERT, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_OEM_CLEAR, VK_PAUSE,
    VK_PRIOR, VK_RMENU, VK_SHIFT, VK_SNAPSHOT,
};

use crate::hotkey::key_of;
use crate::watched_key::held;

/// Waits for the next key to go down. It reads the keys' state rather than
/// hooking them, because Windows doesn't call a process's own low-level
/// keyboard hook for its window while it is registered for raw input, as the
/// settings window's toolkit is.
pub struct KeyCapture {
    /// The keys down since before the wait began, which are not its answer.
    already_down: Vec<u16>,
}

impl KeyCapture {
    pub fn start() -> KeyCapture {
        KeyCapture {
            already_down: candidates().filter(|&vk| held(VIRTUAL_KEY(vk))).collect(),
        }
    }

    /// The key that has gone down, if one has. Call it often enough to see a
    /// quick tap.
    pub fn poll(&mut self) -> Option<Key> {
        self.pressed(|vk| held(VIRTUAL_KEY(vk)))
    }

    fn pressed(&mut self, down: impl Fn(u16) -> bool) -> Option<Key> {
        self.already_down.retain(|&vk| down(vk));
        candidates()
            .find(|vk| down(*vk) && !self.already_down.contains(vk))
            .map(|vk| key_of(vk as u8))
    }
}

/// Every key's code, without the mouse buttons and the codes that stand for
/// either key of a modifier. Right Alt is first because AltGr, as many layouts
/// have it, holds Left Ctrl down too.
fn candidates() -> impl Iterator<Item = u16> {
    let either = [VK_SHIFT.0, VK_CONTROL.0, VK_MENU.0];
    std::iter::once(VK_RMENU.0)
        .chain((VK_BACK.0..=VK_OEM_CLEAR.0).filter(move |vk| !either.contains(vk)))
}

const EXTENDED: u32 = 0x100;

/// What the user's keyboard layout calls the key [`Key::Code`] holds `code`
/// for, if it has a name for it.
pub fn key_label(code: u8) -> Option<String> {
    let scan = match VIRTUAL_KEY(code.into()) {
        // Windows' own mapping gives these the scan codes of other keys.
        VK_PAUSE => 0x45,
        VK_NUMLOCK => 0x45 | EXTENDED,
        VK_SNAPSHOT => 0x37 | EXTENDED,
        vk => {
            let scan = unsafe { MapVirtualKeyW(vk.0.into(), MAPVK_VK_TO_VSC_EX) };
            // It also gives Home and its neighbours the numpad's scan codes,
            // which differ from their own in this alone.
            let navigation = matches!(
                vk,
                VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            );
            let extended = if navigation || scan >> 8 == 0xE0 {
                EXTENDED
            } else {
                0
            };
            scan & 0xFF | extended
        }
    };
    if scan == 0 {
        return None;
    }
    let mut name = [0; 64];
    // It takes the scan code where a key message has it.
    let len = unsafe { GetKeyNameTextW((scan << 16) as i32, &mut name) };
    let name = String::from_utf16_lossy(&name[..len as usize]);
    (!name.trim().is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_CAPITAL, VK_DECIMAL, VK_E, VK_LCONTROL, VK_NUMPAD7, VK_OEM_1, VK_RETURN,
    };

    use super::*;

    fn capture(already_down: &[VIRTUAL_KEY]) -> KeyCapture {
        KeyCapture {
            already_down: already_down.iter().map(|vk| vk.0).collect(),
        }
    }

    fn down(keys: &[VIRTUAL_KEY]) -> impl Fn(u16) -> bool {
        move |vk| keys.contains(&VIRTUAL_KEY(vk))
    }

    #[test]
    fn a_modifier_alone_is_captured_as_the_side_pressed() {
        let pressed = capture(&[]).pressed(down(&[VK_CONTROL, VK_LCONTROL]));
        assert_eq!(pressed, Some(Key::LeftCtrl));
    }

    #[test]
    fn altgr_is_captured_as_right_alt() {
        let pressed = capture(&[]).pressed(down(&[VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU]));
        assert_eq!(pressed, Some(Key::RightAlt));
    }

    #[test]
    fn a_key_already_down_counts_only_once_pressed_again() {
        let mut capture = capture(&[VK_RETURN]);
        assert_eq!(capture.pressed(down(&[VK_RETURN])), None);
        assert_eq!(
            capture.pressed(down(&[VK_RETURN, VK_E])),
            Some(Key::E),
            "another key"
        );
        assert_eq!(capture.pressed(down(&[])), None);
        assert_eq!(capture.pressed(down(&[VK_RETURN])), Some(Key::Enter));
    }

    #[test]
    fn keys_have_their_own_names() {
        // The names follow the layout, so only that they differ is checked.
        let keys = [
            VK_CAPITAL,
            VK_DECIMAL,
            VK_DELETE,
            VK_HOME,
            VK_NUMLOCK,
            VK_NUMPAD7,
            VK_OEM_1,
            VK_PAUSE,
            VK_SNAPSHOT,
        ];
        let mut names: Vec<_> = keys
            .iter()
            .map(|vk| key_label(vk.0 as u8).expect("a name"))
            .collect();
        println!("{names:?}");
        names.sort();
        names.dedup();
        assert_eq!(names.len(), keys.len(), "{names:?}");
    }
}
