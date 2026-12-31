use crate::{
    model::{Hotkey, Key, OUR_INPUT},
    target::win,
};
use std::{
    cell::RefCell,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::*,
    System::Threading::GetCurrentThreadId,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

/// Waits for one key press or click, then stops by itself. Dropping it cancels.
pub struct Capture {
    /// Set by whoever is first: the result or the cancel
    over: Arc<AtomicBool>,
    thread_id: u32,
}

impl Capture {
    /// Next key press with its modifiers. None if the user pressed Escape. The key is not passed on to other programs.
    /// A modifier pressed and released alone counts as a key.
    pub fn key(done: impl FnOnce(Option<(Hotkey, Key)>) + Send + 'static) -> Capture {
        Capture::start(false, |caught| {
            done(match caught {
                Some(Caught::Key(hotkey, key)) => Some((hotkey, key)),
                _ => None,
            })
        })
    }
    /// Screen position of the next left click. None on Escape. The click is not passed on.
    pub fn click(done: impl FnOnce(Option<(i32, i32)>) + Send + 'static) -> Capture {
        Capture::start(true, |caught| {
            done(match caught {
                Some(Caught::Click(x, y)) => Some((x, y)),
                _ => None,
            })
        })
    }

    fn start(clicks: bool, done: impl FnOnce(Option<Caught>) + Send + 'static) -> Capture {
        let over = Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        let (ready, is_ready) = mpsc::channel();
        thread::spawn(move || {
            let caught = wait(clicks, ready);
            if !ended.swap(true, SeqCst) {
                done(caught);
            }
        });
        Capture { over, thread_id: is_ready.recv().expect("capture thread") }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The thread may still have to swallow a release, it ends by itself after that
        if !self.over.swap(true, SeqCst) {
            unsafe { PostThreadMessageW(self.thread_id, WM_APP, 0, 0) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Caught {
    Key(Hotkey, Key),
    Click(i32, i32),
}

thread_local! {
    static CATCHER: RefCell<Catcher> = RefCell::default();
}

fn wait(clicks: bool, ready: mpsc::Sender<u32>) -> Option<Caught> {
    let _pixels = win::real_pixels();
    win::top_priority();
    let mouse = if clicks { win::hook(WH_MOUSE_LL, Some(mouse_hook)).map(Some) } else { Ok(None) };
    let hooks = (win::hook(WH_KEYBOARD_LL, Some(key_hook)), mouse);
    CATCHER.set(Catcher { clicks, passed: win::keys_down(), ..Default::default() });
    let mut msg = MSG::default();
    unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
    let _ = ready.send(unsafe { GetCurrentThreadId() });
    // Without hooks there is nothing to wait for
    if hooks.0.is_err() || hooks.1.is_err() {
        return None;
    }
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if msg.message == WM_APP && CATCHER.with_borrow_mut(Catcher::cancel) {
            break;
        }
    }
    CATCHER.with_borrow(|c| c.caught)
}

unsafe extern "system" fn key_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let k = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && k.dwExtraInfo != OUR_INPUT {
        if CATCHER.with_borrow_mut(|c| c.key(win::hooked_key(k), k.flags & LLKHF_UP == 0)) {
            stop_when_finished();
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let m = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
    if code >= 0 && m.dwExtraInfo != OUR_INPUT && matches!(message as u32, WM_LBUTTONDOWN | WM_LBUTTONUP) {
        let down = message as u32 == WM_LBUTTONDOWN;
        // A press on our own window is for its Cancel button
        let ours = down && win::is_ours(win::window_at(m.pt.x, m.pt.y));
        if !ours && CATCHER.with_borrow_mut(|c| c.click(m.pt.x, m.pt.y, down)) {
            stop_when_finished();
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn stop_when_finished() {
    if CATCHER.with_borrow(Catcher::finished) {
        unsafe { PostQuitMessage(0) };
    }
}

/// Decides what to swallow. No Windows calls, so it can be tested on plain data.
#[derive(Default)]
struct Catcher {
    clicks: bool,
    /// Keys other programs saw going down, so they must see the release too
    passed: Vec<u16>,
    /// Keys nobody else saw
    swallowed: Vec<u16>,
    mouse_swallowed: bool,
    /// A result, Escape or a cancel
    decided: bool,
    caught: Option<Caught>,
}

impl Catcher {
    /// True if the event must not reach other programs
    fn key(&mut self, key: Key, down: bool) -> bool {
        if !down {
            self.passed.retain(|vk| *vk != key.vk);
            let Some(at) = self.swallowed.iter().position(|vk| *vk == key.vk) else { return false };
            self.swallowed.remove(at);
            // A modifier let go without any other key. The left ctrl that Windows adds to AltGr is not one.
            if !self.decided && key.scan != 0x21d {
                self.catch(key);
            }
            return true;
        }
        if self.swallowed.contains(&key.vk) {
            return true;
        }
        if self.decided || self.passed.contains(&key.vk) {
            return false;
        }
        if self.clicks && key.vk != VK_ESCAPE {
            return false;
        }
        if key.vk == VK_ESCAPE {
            self.decided = true;
        } else if !win::is_modifier(key.vk) {
            self.catch(key);
        }
        self.swallowed.push(key.vk);
        true
    }

    fn catch(&mut self, key: Key) {
        let held = self.passed.iter().chain(&self.swallowed).copied();
        self.caught = Some(Caught::Key(win::with_modifiers(key.vk, held), key));
        self.decided = true;
    }

    fn click(&mut self, x: i32, y: i32, down: bool) -> bool {
        if !down {
            return std::mem::take(&mut self.mouse_swallowed);
        }
        if self.decided {
            return false;
        }
        self.caught = Some(Caught::Click(x, y));
        self.decided = true;
        self.mouse_swallowed = true;
        true
    }

    fn cancel(&mut self) -> bool {
        self.decided = true;
        self.finished()
    }

    fn finished(&self) -> bool {
        self.decided && self.swallowed.is_empty() && !self.mouse_swallowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Action;
    use std::time::Duration;

    fn k(vk: u16) -> Key {
        Key { scan: vk, extended: false, vk }
    }

    #[test]
    fn key_with_modifiers() {
        // Shift was already down before, so its release belongs to others
        let mut c = Catcher { passed: vec![VK_LSHIFT], ..Default::default() };
        assert!(c.key(k(VK_LCONTROL), true));
        assert!(c.key(k(VK_F6), true));
        assert!(c.key(k(VK_F6), true), "repeat");
        assert!(!c.key(k(VK_LSHIFT), false));
        assert!(c.key(k(VK_LCONTROL), false));
        assert!(!c.finished());
        assert!(!c.key(k(65), true), "later keys are not ours");
        assert!(c.key(k(VK_F6), false));
        assert!(c.finished());
        let hotkey = Hotkey { vk: VK_F6, ctrl: true, alt: false, shift: true };
        assert_eq!(c.caught, Some(Caught::Key(hotkey, k(VK_F6))));
    }

    #[test]
    fn modifier_alone_and_escape() {
        let mut c = Catcher::default();
        c.key(k(VK_LSHIFT), true);
        assert!(!c.finished());
        c.key(k(VK_LSHIFT), false);
        let hotkey = Hotkey { vk: VK_LSHIFT, ctrl: false, alt: false, shift: false };
        assert_eq!((c.finished(), c.caught), (true, Some(Caught::Key(hotkey, k(VK_LSHIFT)))));

        let mut c = Catcher::default();
        assert!(c.key(k(VK_ESCAPE), true) && !c.finished());
        assert!(c.key(k(VK_ESCAPE), false) && c.finished());
        assert_eq!(c.caught, None);
    }

    #[test]
    fn altgr_is_not_its_added_ctrl() {
        let (ctrl, alt) = (Key { scan: 0x21d, extended: false, vk: VK_LCONTROL }, k(VK_RMENU));
        let mut c = Catcher::default();
        for (key, down) in [(ctrl, true), (alt, true), (ctrl, false), (alt, false)] {
            assert!(c.key(key, down));
        }
        assert!(c.finished() && matches!(c.caught, Some(Caught::Key(_, key)) if key == alt));
    }

    #[test]
    fn click_swallows_press_and_release() {
        let mut c = Catcher { clicks: true, ..Default::default() };
        assert!(!c.click(1, 1, false), "release from before");
        assert!(!c.key(k(65), true), "typing goes on");
        assert!(c.click(-5, 7, true) && !c.finished());
        assert!(c.click(-4, 7, false) && c.finished());
        assert_eq!(c.caught, Some(Caught::Click(-5, 7)));
    }

    /// Presses F20
    #[test]
    #[ignore]
    fn catches_a_real_key_once_or_never() {
        let tap = || {
            for down in [true, false] {
                let mut input = win::input(Action::Key { key: Key { scan: 0x6b, extended: false, vk: VK_F20 }, down });
                input.Anonymous.ki.dwExtraInfo = 1;
                assert!(win::send(&[input]));
            }
        };
        let (send, caught) = mpsc::channel();
        let again = send.clone();
        let capture = Capture::key(move |c| send.send(c).unwrap());
        tap();
        let (hotkey, key) = caught.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!((hotkey.vk, key.scan, key.extended), (VK_F20, 0x6b, false));
        drop(capture);

        drop(Capture::key(move |c| again.send(c).unwrap()));
        tap();
        assert!(caught.recv_timeout(Duration::from_millis(200)).is_err());
    }
}
