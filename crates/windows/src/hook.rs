//! The observing thread (R11, C1): low-level hooks on a thread that does
//! nothing but pump messages and run their callbacks. The mouse hook is always
//! there. The keyboard hook, which Windows calls for every keystroke, is there
//! only while a key is chosen to auto-click.

use std::cell::RefCell;
use std::io;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};

use saw_core::{Button, ButtonEvent, ButtonGate, Direction, Hotkey, Source, Verdict};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_RSHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    LLKHF_UP, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_APP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::tag::source_of;
use crate::watched_key::{PressedScanCode, ScanCode, Seen, WatchedKey, held};

/// Runs on the hook thread with each event the gate sees and the verdict it
/// got, after the gate has decided. It runs inside the hook callback, so it
/// must return as promptly as the gate does (C1).
pub(crate) type ObservedTap = Box<dyn FnMut(ButtonEvent, Verdict) + Send>;

const WM_REINSTALL: u32 = WM_APP;
const WM_STOP: u32 = WM_APP + 1;
const WM_WATCH_KEY: u32 = WM_APP + 2;

/// The left or right button event a hook message carries, if any. Every other
/// message, such as a move, the wheel, or the middle and side buttons, is not
/// the gate's business.
pub(crate) fn button_event(message: u32, extra_info: usize) -> Option<ButtonEvent> {
    let (button, direction) = match message {
        WM_LBUTTONDOWN => (Button::Left, Direction::Down),
        WM_LBUTTONUP => (Button::Left, Direction::Up),
        WM_RBUTTONDOWN => (Button::Right, Direction::Down),
        WM_RBUTTONUP => (Button::Right, Direction::Up),
        _ => return None,
    };
    Some(ButtonEvent {
        button,
        direction,
        source: source_of(extra_info),
    })
}

struct Observer {
    gate: ButtonGate,
    tap: ObservedTap,
    mouse_hook: Option<HHOOK>,
    watched_key: Option<WatchedKey>,
    /// Present only with `watched_key`.
    keyboard_hook: Option<HHOOK>,
    scan: Arc<PressedScanCode>,
}

impl Observer {
    fn observe(&mut self, event: ButtonEvent) -> Verdict {
        let verdict = self.gate.observe(event);
        (self.tap)(event, verdict);
        verdict
    }

    /// The verdict on a keyboard event, or `None` when it is not the gate's.
    fn keyboard_event(&mut self, info: &KBDLLHOOKSTRUCT) -> Option<Verdict> {
        let watched = self.watched_key.as_ref()?;
        let direction = if info.flags.contains(LLKHF_UP) {
            Direction::Up
        } else {
            Direction::Down
        };
        let key = VIRTUAL_KEY(info.vkCode as u16);
        match watched.sees(key, direction)? {
            Seen::ModifierUp { twin } => {
                if !held(twin) {
                    self.gate.interrupt(Button::Key);
                }
                None
            }
            Seen::Key(direction) => {
                let source = source_of(info.dwExtraInfo);
                let pressed = (source, direction) == (Source::Physical, Direction::Down);
                let interrupted = pressed && !watched.modifiers_held();
                if pressed {
                    self.scan.set(ScanCode {
                        code: info.scanCode as u16,
                        // The hook marks Right Shift extended, but the
                        // messages and raw input of a real press don't.
                        extended: info.flags.contains(LLKHF_EXTENDED) && key != VK_RSHIFT,
                    });
                }
                let verdict = self.observe(ButtonEvent {
                    button: Button::Key,
                    direction,
                    source,
                });
                if interrupted {
                    self.gate.interrupt(Button::Key);
                }
                Some(verdict)
            }
        }
    }

    fn unhook(&mut self) {
        for hook in [self.mouse_hook.take(), self.keyboard_hook.take()]
            .into_iter()
            .flatten()
        {
            // Fails only for a hook Windows already removed (C1).
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
    }
}

thread_local! {
    /// A hook callback is a plain function that Windows runs on the thread
    /// that installed it, so it finds that thread's gate here.
    static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) };
}

/// Owns the hook thread. Dropping it removes the hooks and joins the thread.
pub(crate) struct HookThread {
    remote: HookRemote,
    thread: Option<JoinHandle<()>>,
    handover: Option<mpsc::SyncSender<(ButtonGate, ObservedTap)>>,
    installed: mpsc::Receiver<io::Result<()>>,
}

/// What the scheduler holds to direct the hook thread. Its requests are
/// queued there and return at once.
#[derive(Clone)]
pub(crate) struct HookRemote {
    thread_id: u32,
    /// The key the next `WM_WATCH_KEY` changes to.
    key: Arc<Mutex<Option<Hotkey>>>,
    scan: Arc<PressedScanCode>,
}

impl HookRemote {
    /// Replaces the hooks (D8).
    pub(crate) fn reinstall(&self) {
        self.post(WM_REINSTALL);
    }

    pub(crate) fn watch_key(&self, key: Option<Hotkey>) {
        *self.key.lock().unwrap_or_else(PoisonError::into_inner) = key;
        self.post(WM_WATCH_KEY);
    }

    /// The scan code of the watched key's last physical press.
    pub(crate) fn pressed_scan_code(&self) -> ScanCode {
        self.scan.get()
    }

    fn post(&self, message: u32) {
        // Posting fails only once the hook thread has exited, when there is
        // no hook left to direct.
        let _ = unsafe { PostThreadMessageW(self.thread_id, message, WPARAM(0), LPARAM(0)) };
    }
}

impl HookThread {
    /// Starts the thread, not yet observing: the gate comes later through
    /// [`HookThread::observe`], because the core creates it from a backend
    /// that needs this thread's id. Returns once the thread can receive
    /// messages.
    pub(crate) fn spawn() -> io::Result<HookThread> {
        let (id_tx, id_rx) = mpsc::sync_channel(1);
        let (handover, handed_over) = mpsc::sync_channel::<(ButtonGate, ObservedTap)>(1);
        let (installed_tx, installed) = mpsc::sync_channel(1);
        let key = Arc::new(Mutex::new(None));
        let next_key = Arc::clone(&key);
        let scan = Arc::new(PressedScanCode::default());
        let pressed = Arc::clone(&scan);
        let thread = thread::Builder::new()
            .name("saw-hook".into())
            .spawn(move || {
                let mut msg = MSG::default();
                // Creates this thread's message queue, so posts to it from now
                // on are kept.
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                if id_tx.send(unsafe { GetCurrentThreadId() }).is_err() {
                    return;
                }
                let Ok((gate, tap)) = handed_over.recv() else {
                    return;
                };
                OBSERVER.set(Some(Observer {
                    gate,
                    tap,
                    mouse_hook: None,
                    watched_key: None,
                    keyboard_hook: None,
                    scan: pressed,
                }));
                let result = install_mouse();
                let ok = result.is_ok();
                let _ = installed_tx.send(result);
                if ok {
                    pump(&next_key);
                }
                if let Some(mut observer) = OBSERVER.take() {
                    observer.unhook();
                }
            })?;
        let thread_id = id_rx
            .recv()
            .map_err(|_| io::Error::other("the hook thread exited before starting"))?;
        Ok(HookThread {
            remote: HookRemote {
                thread_id,
                key,
                scan,
            },
            thread: Some(thread),
            handover: Some(handover),
            installed,
        })
    }

    pub(crate) fn remote(&self) -> HookRemote {
        self.remote.clone()
    }

    /// Hands the thread its gate and installs the mouse hook, returning once
    /// it is in place.
    pub(crate) fn observe(&mut self, gate: ButtonGate, tap: ObservedTap) -> io::Result<()> {
        let gone = || io::Error::other("the hook thread exited");
        self.handover
            .take()
            .ok_or_else(|| io::Error::other("the hook thread is already observing"))?
            .send((gate, tap))
            .map_err(|_| gone())?;
        self.installed.recv().map_err(|_| gone())?
    }
}

impl Drop for HookThread {
    fn drop(&mut self) {
        // A thread still waiting for its gate exits when the sender goes.
        self.handover = None;
        self.remote.post(WM_STOP);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn pump(next_key: &Mutex<Option<Hotkey>>) {
    let mut msg = MSG::default();
    loop {
        // 0 is WM_QUIT and -1 an error; neither leaves anything to pump.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            return;
        }
        match msg.message {
            WM_STOP => return,
            WM_REINSTALL => reinstall(),
            WM_WATCH_KEY => {
                let key = *next_key.lock().unwrap_or_else(PoisonError::into_inner);
                watch_key(key);
            }
            _ => {}
        }
    }
}

fn install(kind: WINDOWS_HOOK_ID, callback: HOOKPROC) -> io::Result<HHOOK> {
    let module = unsafe { GetModuleHandleW(None) }?;
    Ok(unsafe { SetWindowsHookExW(kind, callback, Some(HINSTANCE(module.0)), 0) }?)
}

fn install_mouse() -> io::Result<()> {
    let hook = install(WH_MOUSE_LL, Some(mouse_proc))?;
    OBSERVER.with_borrow_mut(|o| {
        if let Some(o) = o {
            o.mouse_hook = Some(hook);
        }
    });
    Ok(())
}

/// Installs the keyboard hook if a key is watched.
fn install_keyboard() {
    OBSERVER.with_borrow_mut(|o| {
        if let Some(o) = o
            && o.watched_key.is_some()
        {
            o.keyboard_hook = install(WH_KEYBOARD_LL, Some(keyboard_proc)).ok();
        }
    });
}

/// D8: unhook, forget what applications hold, install. The reset runs between
/// the two, on this thread, so it lands before the new hooks' first event.
fn reinstall() {
    replace_hooks(|_| {});
}

fn watch_key(key: Option<Hotkey>) {
    replace_hooks(|o| {
        o.watched_key = key.map(WatchedKey::new);
        o.gate.reset_key();
    });
}

/// Replaces the hooks, with `change` made while there are none.
fn replace_hooks(change: impl FnOnce(&mut Observer)) {
    OBSERVER.with_borrow_mut(|o| {
        let Some(o) = o else { return };
        o.unhook();
        o.gate.reset_delivered();
        change(o);
    });
    // A failed install leaves no hook; the scheduler's idle reinstall retries
    // it, and no burst can start meanwhile because no press is seen.
    let _ = install_mouse();
    install_keyboard();
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // For HC_ACTION, lparam points at the event's MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if let Some(event) = button_event(wparam.0 as u32, info.dwExtraInfo) {
            let verdict = with_observer(|o| Some(o.observe(event)));
            if verdict == Some(Verdict::Suppress) {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // For HC_ACTION, lparam points at the event's KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if with_observer(|o| o.keyboard_event(info)) == Some(Verdict::Suppress) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Runs `decide` on this thread's observer. A callback runs only while this
/// thread waits in GetMessageW, never inside another borrow, so the borrow
/// always succeeds; no verdict, which passes the event, is the safe answer if
/// it didn't.
fn with_observer(decide: impl FnOnce(&mut Observer) -> Option<Verdict>) -> Option<Verdict> {
    OBSERVER.with(|o| decide(o.try_borrow_mut().ok()?.as_mut()?))
}

#[cfg(test)]
mod tests {
    use saw_core::Source;
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_XBUTTONDOWN,
    };

    use super::*;
    use crate::tag::OWN_EVENT_TAG;

    #[test]
    fn left_and_right_messages_become_events() {
        let cases = [
            (WM_LBUTTONDOWN, Button::Left, Direction::Down),
            (WM_LBUTTONUP, Button::Left, Direction::Up),
            (WM_RBUTTONDOWN, Button::Right, Direction::Down),
            (WM_RBUTTONUP, Button::Right, Direction::Up),
        ];
        for (message, button, direction) in cases {
            assert_eq!(
                button_event(message, 0),
                Some(ButtonEvent {
                    button,
                    direction,
                    source: Source::Physical
                })
            );
            assert_eq!(
                button_event(message, OWN_EVENT_TAG).map(|e| e.source),
                Some(Source::Tagged)
            );
        }
    }

    #[test]
    fn other_messages_are_not_the_gates() {
        for message in [WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MBUTTONDOWN, WM_XBUTTONDOWN] {
            assert_eq!(button_event(message, OWN_EVENT_TAG), None);
        }
    }
}
