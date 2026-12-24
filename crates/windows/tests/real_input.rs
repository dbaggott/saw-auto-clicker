//! The backend on the real Windows desktop: the hook, `SendInput`, the timer
//! and `RegisterHotKey`. These move the cursor, click and
//! type, so they belong on a
//! CI runner or a machine nobody is using.

#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use saw_core::{
    Apps, Button, ButtonEvent, ClickButtons, Direction, Hotkey, HotkeyError, Inject, Key,
    Modifiers, Observe, RegisterHotkey, Settings, Source, StdClock, Target, Verdict,
};
use saw_windows::{Clicker, HotkeyThread, ThrottlingOptOuts};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_E, VK_F20, VK_F21, VK_LSHIFT,
    VK_RSHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, MSG, PostThreadMessageW, RI_KEY_BREAK, RI_KEY_E0,
    SetCursorPos, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

/// Held by each test that has a [`Clicker`]: the hooks see the whole desktop,
/// so two at once would act on each other's input.
fn desktop() -> MutexGuard<'static, ()> {
    static DESKTOP: Mutex<()> = Mutex::new(());
    DESKTOP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This test executable as the one allowed app.
fn this_app() -> Apps {
    let exe = std::env::current_exe().unwrap();
    let mut apps = Apps::default();
    apps.add(exe.file_name().unwrap().to_str().unwrap())
        .unwrap();
    apps
}

/// Another program's injection, untagged, which the backend must treat as a
/// physical press (R10).
fn send_untagged(flags: MOUSE_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..MOUSEINPUT::default()
            },
        },
    };
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "SendInput: {}", std::io::Error::last_os_error());
}

const E_SCAN_CODE: u16 = 0x12;

/// As [`send_untagged`], for a key.
fn send_untagged_key(key: VIRTUAL_KEY, scan: u16, direction: Direction) {
    send_key_input(key, scan, KEYBD_EVENT_FLAGS::default(), direction);
}

/// A key by its scan code alone, leaving Windows to find the virtual key as it
/// does for a keyboard's.
fn send_scan_code(scan: u16, extended: bool, direction: Direction) {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    send_key_input(VIRTUAL_KEY(0), scan, flags, direction);
}

fn send_key_input(key: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS, direction: Direction) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan,
                dwFlags: match direction {
                    Direction::Down => flags,
                    Direction::Up => flags | KEYEVENTF_KEYUP,
                },
                ..KEYBDINPUT::default()
            },
        },
    };
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "SendInput: {}", std::io::Error::last_os_error());
}

fn e(direction: Direction) {
    send_untagged_key(VK_E, E_SCAN_CODE, direction);
}

/// What an application learns of a key: from its window messages, and from raw
/// input, which many games read instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyReceived {
    raw: bool,
    key: u16,
    scan: u16,
    extended: bool,
    direction: Direction,
}

/// The key event `msg` carries, if any.
unsafe fn key_received(msg: &MSG) -> Option<KeyReceived> {
    let direction = |up| if up { Direction::Up } else { Direction::Down };
    match msg.message {
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => Some(KeyReceived {
            raw: false,
            key: msg.wParam.0 as u16,
            scan: (msg.lParam.0 >> 16) as u16 & 0xFF,
            extended: msg.lParam.0 >> 24 & 1 != 0,
            direction: direction(matches!(msg.message, WM_KEYUP | WM_SYSKEYUP)),
        }),
        WM_INPUT => {
            let mut input = RAWINPUT::default();
            let mut size = size_of::<RAWINPUT>() as u32;
            let read = unsafe {
                GetRawInputData(
                    HRAWINPUT(msg.lParam.0 as *mut _),
                    RID_INPUT,
                    Some((&raw mut input).cast()),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            assert_ne!(read, u32::MAX, "GetRawInputData");
            let keyboard = unsafe { input.data.keyboard };
            Some(KeyReceived {
                raw: true,
                key: keyboard.VKey,
                scan: keyboard.MakeCode,
                extended: u32::from(keyboard.Flags) & RI_KEY_E0 != 0,
                direction: direction(u32::from(keyboard.Flags) & RI_KEY_BREAK != 0),
            })
        }
        _ => None,
    }
}

/// A topmost window of this process under the cursor, so the target check
/// sees a target it can read, the test's own executable, and the clicks land
/// somewhere harmless.
struct TargetWindow {
    thread_id: u32,
    thread: Option<thread::JoinHandle<()>>,
}

impl TargetWindow {
    fn under_cursor() -> TargetWindow {
        TargetWindow::handling(|_| {}, |_| {})
    }

    /// Calls `on_created` with the window and `on_message` with each message
    /// it gets, on the window's thread.
    fn handling(
        on_created: impl FnOnce(HWND) + Send + 'static,
        mut on_message: impl FnMut(&MSG) + Send + 'static,
    ) -> TargetWindow {
        let (ready_tx, ready) = mpsc::channel();
        let thread = thread::spawn(move || unsafe {
            let mut cursor = Default::default();
            GetCursorPos(&mut cursor).unwrap();
            let window = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("BUTTON"),
                w!("saw-windows test target"),
                WS_POPUP | WS_VISIBLE,
                cursor.x - 100,
                cursor.y - 100,
                200,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            SetCursorPos(cursor.x, cursor.y).unwrap();
            on_created(window);
            ready_tx.send(GetCurrentThreadId()).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                on_message(&msg);
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(window);
        });
        TargetWindow {
            thread_id: ready.recv().unwrap(),
            thread: Some(thread),
        }
    }
}

const READY: &str = "key target ready";

/// Not a test: the process [`KeyTarget`] starts. It prints each key event its
/// window gets until its standard input closes.
#[test]
#[ignore = "run by the tests that need it"]
fn key_target_process() {
    let _target = TargetWindow::handling(
        |window| {
            let keyboard = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                hwndTarget: window,
                ..RAWINPUTDEVICE::default()
            };
            unsafe {
                RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32).unwrap();
            }
        },
        |msg| {
            if let Some(k) = unsafe { key_received(msg) } {
                let kind = if k.raw { "raw" } else { "message" };
                println!(
                    "{kind} {} {} {} {:?}",
                    k.key, k.scan, k.extended, k.direction
                );
            }
        },
    );
    println!("{READY}");
    let _ = std::io::stdin().read_line(&mut String::new());
}

/// A window that reports the keys it gets, in a process of its own as a game
/// is: Windows doesn't call a process's own low-level keyboard hook for a
/// window of that process while it is registered for raw input.
struct KeyTarget {
    process: Child,
    keys: Arc<Mutex<Vec<KeyReceived>>>,
}

impl KeyTarget {
    /// Starts it and clicks its window, which gives it the focus.
    fn focused() -> KeyTarget {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", "key_target_process"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        // The test harness can print on the same line first.
        assert!(lines.any(|line| line.unwrap().ends_with(READY)));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&keys);
        thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                let words: Vec<&str> = line.split(' ').collect();
                if let [kind @ ("raw" | "message"), key, scan, extended, direction] = words[..] {
                    received.lock().unwrap().push(KeyReceived {
                        raw: kind == "raw",
                        key: key.parse().unwrap(),
                        scan: scan.parse().unwrap(),
                        extended: extended.parse().unwrap(),
                        direction: if direction == "Up" {
                            Direction::Up
                        } else {
                            Direction::Down
                        },
                    });
                }
            }
        });
        let target = KeyTarget { process, keys };
        send_untagged(MOUSEEVENTF_LEFTDOWN);
        send_untagged(MOUSEEVENTF_LEFTUP);
        thread::sleep(Duration::from_millis(300));
        let mut foreground = 0;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut foreground)) };
        assert_eq!(foreground, target.process.id(), "the target has no focus");
        target
    }

    /// Takes every key event received since the last call.
    fn take(&self) -> Vec<KeyReceived> {
        std::mem::take(&mut *self.keys.lock().unwrap())
    }

    /// Takes the directions received for E since the last call, checking that
    /// each carried its scan code: through window messages, then raw input.
    fn take_e(&self) -> [Vec<Direction>; 2] {
        let keys = self.take();
        [false, true].map(|raw| {
            keys.iter()
                .filter(|k| k.raw == raw && k.key == VK_E.0)
                .inspect(|k| assert_eq!(k.scan, E_SCAN_CODE, "{k:?}"))
                .map(|k| k.direction)
                .collect()
        })
    }
}

impl Drop for KeyTarget {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for TargetWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn a_held_button_auto_clicks_through_the_real_hook() {
    let _desktop = desktop();
    let _target = TargetWindow::under_cursor();
    let observed = Arc::new(Mutex::new(Vec::<(ButtonEvent, Verdict)>::new()));
    let log = Arc::clone(&observed);
    let settings = Settings::new(
        20,
        Duration::from_millis(100),
        false,
        ClickButtons::Both,
        None,
    )
    .unwrap()
    .with_apps(this_app());
    let clicker = Clicker::start(
        settings,
        ThrottlingOptOuts::default(),
        |_| {},
        move |event, verdict| log.lock().unwrap().push((event, verdict)),
    )
    .unwrap();
    clicker.controller().set_enabled(true);
    // Enabling reinstalls the hook; let that land before pressing.
    thread::sleep(Duration::from_millis(200));

    send_untagged(MOUSEEVENTF_LEFTDOWN);
    thread::sleep(Duration::from_millis(700));
    send_untagged(MOUSEEVENTF_LEFTUP);
    thread::sleep(Duration::from_millis(200));
    clicker.shutdown().unwrap();

    let observed = observed.lock().unwrap();
    let left: Vec<_> = observed
        .iter()
        .filter(|(e, _)| e.button == Button::Left)
        .collect();
    let physical = |direction| ButtonEvent {
        button: Button::Left,
        direction,
        source: Source::Physical,
    };
    assert_eq!(
        left.first().map(|(e, v)| (*e, *v)),
        Some((physical(Direction::Down), Verdict::Pass)),
        "{observed:?}"
    );
    let clicks = left
        .iter()
        .filter(|(e, v)| {
            e.source == Source::Tagged && e.direction == Direction::Down && *v == Verdict::Pass
        })
        .count();
    // 600 ms of burst at 20 CPS is about 12 clicks; the bound only shows the
    // loop runs on real input, not its rate, which is A1's job.
    assert!(clicks >= 5, "{clicks} clicks: {observed:?}");
    let passed: Vec<Direction> = left
        .iter()
        .filter(|(_, v)| *v == Verdict::Pass)
        .map(|(e, _)| e.direction)
        .collect();
    assert!(passed.windows(2).all(|w| w[0] != w[1]), "{passed:?}");
    assert_eq!(passed.last(), Some(&Direction::Up), "{observed:?}");
}

fn holding_e(modifiers: Modifiers) -> Clicker {
    holding(Hotkey {
        modifiers,
        key: Key::E,
    })
}

fn holding(held: Hotkey) -> Clicker {
    let settings = Settings::new(
        100,
        Duration::from_millis(100),
        false,
        ClickButtons::Key(held),
        None,
    )
    .unwrap()
    .with_apps(this_app());
    let clicker =
        Clicker::start(settings, ThrottlingOptOuts::default(), |_| {}, |_, _| {}).unwrap();
    clicker.controller().set_enabled(true);
    thread::sleep(Duration::from_millis(200));
    clicker
}

/// Each press is released, the last one included. A second release in a row is
/// allowed: the app adds one when its last press may overtake the user's.
fn assert_ends_released(received: &[Direction], what: &str) {
    let down = Direction::Down;
    assert!(
        received.windows(2).all(|w| w != [down, down]),
        "{what}: {received:?}"
    );
    assert_eq!(received.last(), Some(&Direction::Up), "{what}");
}

#[test]
fn a_held_key_auto_presses_in_the_foreground_window_despite_its_repeats() {
    let _desktop = desktop();
    let target = KeyTarget::focused();
    let clicker = holding_e(Modifiers::default());
    target.take_e();

    e(Direction::Down);
    thread::sleep(Duration::from_millis(300));
    // A held key repeats its down.
    for _ in 0..20 {
        e(Direction::Down);
        thread::sleep(Duration::from_millis(30));
    }
    e(Direction::Up);
    thread::sleep(Duration::from_millis(200));
    clicker.shutdown().unwrap();

    for (received, how) in target.take_e().into_iter().zip(["messages", "raw input"]) {
        let presses = received.iter().filter(|d| **d == Direction::Down).count();
        eprintln!("{how}: {presses} presses in about 800 ms at 100 CPS");
        assert!(presses >= 20, "{how}: {received:?}");
        assert_ends_released(&received, how);
    }
}

/// Left and right Win are left out: a tap of either opens the Start menu, which
/// takes the focus.
#[test]
fn any_key_alone_auto_presses_exactly_as_it_was_pressed() {
    let _desktop = desktop();
    let target = KeyTarget::focused();
    let semicolon = Key::Code(0xBA);
    let caps_lock = Key::Code(0x14);
    let numpad_divide = Key::Code(0x6F);
    for (key, scan, extended) in [
        (Key::LeftCtrl, 0x1D, false),
        (Key::RightCtrl, 0x1D, true),
        (Key::LeftShift, 0x2A, false),
        (Key::RightShift, 0x36, false),
        (Key::LeftAlt, 0x38, false),
        (Key::RightAlt, 0x38, true),
        (semicolon, 0x27, false),
        (caps_lock, 0x3A, false),
        (numpad_divide, 0x35, true),
    ] {
        let clicker = holding(Hotkey {
            modifiers: Modifiers::default(),
            key,
        });
        target.take();
        send_scan_code(scan, extended, Direction::Down);
        thread::sleep(Duration::from_millis(500));
        send_scan_code(scan, extended, Direction::Up);
        thread::sleep(Duration::from_millis(200));
        clicker.shutdown().unwrap();

        let received = target.take();
        for raw in [false, true] {
            let events: Vec<_> = received.iter().filter(|k| k.raw == raw).collect();
            let what = format!("{key:?}, raw input {raw}: {events:?}");
            let presses = events.iter().filter(|k| k.direction == Direction::Down);
            assert!(presses.count() >= 10, "{what}");
            // The first is the press itself, which the rest repeat.
            let pressed = events[0];
            assert!(
                events.iter().all(|k| (k.key, k.scan, k.extended)
                    == (pressed.key, pressed.scan, pressed.extended)),
                "{what}"
            );
            let directions: Vec<_> = events.iter().map(|k| k.direction).collect();
            assert_ends_released(&directions, &what);
        }
    }
}

#[test]
fn a_key_with_a_modifier_auto_presses_only_while_the_modifier_is_held() {
    let _desktop = desktop();
    let target = KeyTarget::focused();
    let clicker = holding_e(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    target.take_e();
    let shift = |direction| send_untagged_key(VK_LSHIFT, 0x2A, direction);
    let right_shift = |direction| send_untagged_key(VK_RSHIFT, 0x36, direction);
    let hold = Duration::from_millis(400);

    e(Direction::Down);
    thread::sleep(hold);
    e(Direction::Up);
    thread::sleep(Duration::from_millis(100));
    for received in target.take_e() {
        assert_eq!(received, [Direction::Down, Direction::Up], "without Shift");
    }

    shift(Direction::Down);
    e(Direction::Down);
    thread::sleep(hold);
    target.take_e();
    right_shift(Direction::Down);
    right_shift(Direction::Up);
    thread::sleep(hold);
    shift(Direction::Up);
    thread::sleep(Duration::from_millis(100));
    for received in target.take_e() {
        assert!(received.len() >= 20, "after the other Shift: {received:?}");
    }
    thread::sleep(hold);
    for received in target.take_e() {
        assert!(received.is_empty(), "after Shift: {received:?}");
    }
    e(Direction::Up);
    clicker.shutdown().unwrap();
}

struct Inert;

impl Observe for Inert {
    fn reinstall(&mut self) {}

    fn watch_key(&mut self, _: Option<Hotkey>) {}
}

impl Inject for Inert {
    fn inject(&mut self, _: Button, _: Direction) {}

    fn target(&mut self, _: Button) -> Target {
        Target {
            injectable: false,
            app: None,
        }
    }
}

fn ctrl_alt_shift(key: Key) -> Hotkey {
    Hotkey {
        modifiers: Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            meta: false,
        },
        key,
    }
}

/// Whether some thread already holds Ctrl+Alt+Shift+`vk`, tested by trying to
/// take it from a fresh thread.
fn held_elsewhere(vk: u16) -> bool {
    thread::spawn(move || unsafe {
        let modifiers = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        let free = RegisterHotKey(None, 7, modifiers, u32::from(vk)).is_ok();
        if free {
            UnregisterHotKey(None, 7).unwrap();
        }
        !free
    })
    .join()
    .unwrap()
}

#[test]
fn a_taken_hotkey_is_refused_and_the_previous_one_keeps_working() {
    // Another holder of F20, on a thread that keeps it until told to stop.
    let (stop_tx, stop) = mpsc::channel::<()>();
    let (held_tx, held) = mpsc::channel();
    let holder = thread::spawn(move || unsafe {
        let modifiers = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        RegisterHotKey(None, 1, modifiers, u32::from(VK_F20.0)).unwrap();
        held_tx.send(()).unwrap();
        let _ = stop.recv();
        UnregisterHotKey(None, 1).unwrap();
    });
    held.recv().unwrap();

    // The hotkey thread only needs a controller to toggle; a clicker's own
    // would put the real mouse hook into this test too.
    let (_gate, scheduler) = saw_core::spawn(
        Inert,
        Arc::new(StdClock::new()),
        Settings::default(),
        |_| {},
    )
    .unwrap();
    let mut hotkeys = HotkeyThread::spawn(scheduler.controller()).unwrap();

    hotkeys.register(Some(ctrl_alt_shift(Key::F21))).unwrap();
    assert!(held_elsewhere(VK_F21.0));
    assert_eq!(
        hotkeys.register(Some(ctrl_alt_shift(Key::F20))),
        Err(HotkeyError::Taken)
    );
    assert!(held_elsewhere(VK_F21.0), "the previous hotkey was dropped");

    hotkeys.register(None).unwrap();
    assert!(!held_elsewhere(VK_F21.0), "None did not unregister");
    hotkeys.register(Some(ctrl_alt_shift(Key::F21))).unwrap();
    drop(hotkeys);
    assert!(!held_elsewhere(VK_F21.0), "dropping did not unregister");
    stop_tx.send(()).unwrap();
    holder.join().unwrap();
    scheduler.shutdown().unwrap();
}
