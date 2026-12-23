use std::io;
use std::mem::size_of;
use std::sync::Arc;

use saw_core::{
    Button, ButtonEvent, Controller, Direction, Hotkey, Inject, Observe, SchedulerHandle, Settings,
    Status, Target, Verdict,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};

use crate::ThrottlingOptOuts;
use crate::clock::WaitableTimerClock;
use crate::hook::{HookRemote, HookThread};
use crate::hotkey::virtual_key;
use crate::tag::OWN_EVENT_TAG;
use crate::target::TargetCheck;
use crate::throttling;
use crate::watched_key::ScanCode;

/// The core running on real Windows input: the hook thread observing, the
/// scheduler injecting on a high-resolution timer. Starts disabled.
pub struct Clicker {
    scheduler: SchedulerHandle,
    hook: HookThread,
    throttling: ThrottlingOptOuts,
}

impl Clicker {
    /// `on_status` runs on the scheduler thread and `on_observed` inside the
    /// hook callback, so neither may block. `on_observed` sees every event of
    /// the buttons and the chosen key with the gate's verdict.
    pub fn start(
        settings: Settings,
        throttling: ThrottlingOptOuts,
        on_status: impl FnMut(Status) + Send + 'static,
        on_observed: impl FnMut(ButtonEvent, Verdict) + Send + 'static,
    ) -> io::Result<Clicker> {
        let throttling = throttling::opt_out(throttling);
        let mut hook = HookThread::spawn()?;
        let backend = Backend {
            hook: hook.remote(),
            key: None,
            target: TargetCheck::new()?,
        };
        let (gate, scheduler) = saw_core::spawn(
            backend,
            Arc::new(WaitableTimerClock::new()?),
            settings,
            on_status,
        )?;
        if let Err(e) = hook.observe(gate, Box::new(on_observed)) {
            // Disabled with nothing observed, so the scheduler has no burst
            // to close and exits at once.
            let _ = scheduler.shutdown();
            return Err(e);
        }
        Ok(Clicker {
            scheduler,
            hook,
            throttling,
        })
    }

    /// The throttling opt-outs Windows accepted, which can be fewer than
    /// were asked for on a Windows version that lacks a mechanism.
    pub fn throttling_opt_outs(&self) -> ThrottlingOptOuts {
        self.throttling
    }

    pub fn controller(&self) -> Controller {
        self.scheduler.controller()
    }

    /// Stops the scheduler while the hook still observes, so a burst's final
    /// down can pass the gate (D7), then removes the hooks.
    pub fn shutdown(self) -> std::thread::Result<()> {
        let result = self.scheduler.shutdown();
        drop(self.hook);
        result
    }
}

struct Backend {
    hook: HookRemote,
    /// The watched key, which [`Button::Key`] injects.
    key: Option<VIRTUAL_KEY>,
    target: TargetCheck,
}

impl Observe for Backend {
    fn reinstall(&mut self) {
        self.hook.reinstall();
    }

    fn watch_key(&mut self, key: Option<Hotkey>) {
        self.key = key.map(|k| virtual_key(k.key));
        self.hook.watch_key(key);
    }
}

impl Inject for Backend {
    fn inject(&mut self, button: Button, direction: Direction) {
        let input = match (button, direction) {
            (Button::Left, Direction::Down) => mouse_input(MOUSEEVENTF_LEFTDOWN),
            (Button::Left, Direction::Up) => mouse_input(MOUSEEVENTF_LEFTUP),
            (Button::Right, Direction::Down) => mouse_input(MOUSEEVENTF_RIGHTDOWN),
            (Button::Right, Direction::Up) => mouse_input(MOUSEEVENTF_RIGHTUP),
            (Button::Key, direction) => {
                // A burst needs a press, which only a watched key can have.
                let Some(key) = self.key else { return };
                key_input(key, self.hook.pressed_scan_code(), direction)
            }
        };
        // An injection that never reaches the hook, refused here or blocked
        // silently by UIPI (C5), never echoes, and the scheduler's liveness
        // check handles that the same way as a dead hook (D8).
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }

    fn target(&mut self, button: Button) -> Target {
        self.target.target(button)
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                dwExtraInfo: OWN_EVENT_TAG,
                ..MOUSEINPUT::default()
            },
        },
    }
}

/// Carries both codes: the virtual key decides which key it is, so the hook
/// sees the watched key whatever the foreground app's keyboard layout, and the
/// scan code is there for games that read that.
fn key_input(key: VIRTUAL_KEY, scan: ScanCode, direction: Direction) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS::default();
    if scan.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if direction == Direction::Up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan.code,
                dwFlags: flags,
                dwExtraInfo: OWN_EVENT_TAG,
                ..KEYBDINPUT::default()
            },
        },
    }
}
