use crate::{
    model::{Action, Button, Hotkey, Key, Macro, OUR_INPUT, Step},
    target::win,
};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::Threading::GetCurrentThreadId,
        UI::{Input::KeyboardAndMouse::*, Input::*, WindowsAndMessaging::*},
    },
    w,
};

pub struct RecordOptions {
    /// Save positions relative to the window that is in front when recording starts
    pub follow_window: bool,
    /// Our own hotkeys, left out of the recording
    pub ignore: Vec<Hotkey>,
}

pub struct Recorder {
    count: Arc<AtomicUsize>,
    thread_id: u32,
    thread: Option<JoinHandle<Macro>>,
}

impl Recorder {
    pub fn start(options: RecordOptions) -> io::Result<Recorder> {
        let count = Arc::new(AtomicUsize::new(0));
        let (ready, is_ready) = mpsc::channel();
        let counter = count.clone();
        let thread = thread::spawn(move || {
            record(options, counter, &ready).unwrap_or_else(|error| {
                let _ = ready.send(Err(error));
                Macro::default()
            })
        });
        let thread_id = is_ready.recv().map_err(io::Error::other)??;
        Ok(Recorder { count, thread_id, thread: Some(thread) })
    }
    /// Steps recorded so far
    pub fn count(&self) -> usize {
        self.count.load(Relaxed)
    }
    pub fn stop(mut self) -> Macro {
        self.finish().unwrap_or_default()
    }
    fn finish(&mut self) -> Option<Macro> {
        let thread = self.thread.take()?;
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        thread.join().ok()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish();
    }
}

// The hooks run on the recording thread and cannot be given arguments
thread_local! {
    static LOG: RefCell<Option<(Instant, Log)>> = const { RefCell::new(None) };
}

fn with_log(f: impl FnOnce(&mut Log, u64)) {
    LOG.with_borrow_mut(|log| {
        if let Some((start, log)) = log {
            f(log, start.elapsed().as_micros() as u64);
        }
    });
}

fn record(options: RecordOptions, count: Arc<AtomicUsize>, ready: &mpsc::Sender<io::Result<u32>>) -> io::Result<Macro> {
    let _pixels = win::real_pixels();
    win::top_priority();
    let window = if options.follow_window { win::front_window() } else { None };
    let target = window.and_then(win::describe);
    let window = window.filter(|_| target.is_some());

    let mut log = Log::new(options.ignore, count);
    log.set_origin(window.and_then(win::place));
    LOG.set(Some((Instant::now(), log)));
    let _raw = RawMouse::listen()?;
    let _mouse = win::hook(WH_MOUSE_LL, Some(mouse_hook))?;
    let _keys = win::hook(WH_KEYBOARD_LL, Some(key_hook))?;
    // Input waits for our hooks from here on, so nothing changes between this and the first message
    with_log(|log, _| log.already_down(win::keys_down()));
    unsafe { SetTimer(null_mut(), 0, 100, None) };
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    let mut checked = Instant::now();
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        match msg.message {
            WM_INPUT => raw_mouse(msg.lParam),
            WM_TIMER | WM_APP => {
                if let Some(place) = window.and_then(win::place) {
                    with_log(|log, _| log.set_origin(Some(place)));
                }
            }
            _ => {}
        }
        // Only between movements, so none is saved both as a position and as raw movement
        if checked.elapsed() > Duration::from_millis(8) && unsafe { GetQueueStatus(QS_RAWINPUT) } >> 16 == 0 {
            checked = Instant::now();
            let captured = win::cursor_captured();
            with_log(|log, _| log.captured = captured);
        }
        unsafe { DispatchMessageW(&msg) };
    }
    let (start, log) = LOG.take().expect("set above");
    let end = start.elapsed().as_micros() as u64;
    let mut steps = log.finish(end);
    keep_end(&mut steps, end);
    Ok(Macro { steps, target })
}

/// Raw mouse input, sent to a hidden window until dropped
struct RawMouse(HWND);

impl RawMouse {
    fn listen() -> io::Result<RawMouse> {
        let hwnd = unsafe {
            CreateWindowExW(0, w!("STATIC"), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let raw = RawMouse(hwnd);
        if raw.register(RIDEV_INPUTSINK, hwnd) { Ok(raw) } else { Err(io::Error::last_os_error()) }
    }
    fn register(&self, flags: u32, hwnd: HWND) -> bool {
        // Page 1 usage 2 is any mouse
        let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: hwnd };
        unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
    }
}

impl Drop for RawMouse {
    fn drop(&mut self) {
        self.register(RIDEV_REMOVE, null_mut());
        unsafe { DestroyWindow(self.0) };
    }
}

fn raw_mouse(handle: LPARAM) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let mouse = unsafe {
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let read = GetRawInputData(handle as HRAWINPUT, RID_INPUT, (&raw mut raw).cast(), &mut size, header);
        if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE {
            return;
        }
        raw.data.mouse
    };
    if mouse.ulExtraInformation as usize == OUR_INPUT {
        return;
    }
    // Raw input names the physical button, hooks the one it acts as
    let (press, release) = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } == 0 {
        (RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP)
    } else {
        (RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP)
    };
    let buttons = unsafe { mouse.Anonymous.Anonymous.usButtonFlags } as u32;
    with_log(|log, t| {
        log.raw_move(t, mouse.lLastX, mouse.lLastY, mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0);
        if buttons & (press | release) != 0 {
            log.raw_button(buttons & press != 0);
        }
    });
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let m = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
    if code >= 0 && m.dwExtraInfo != OUR_INPUT {
        let at = (m.pt.x, m.pt.y);
        let high = (m.mouseData >> 16) as u16;
        let side = if high == 1 { Button::X1 } else { Button::X2 };
        let button = |button, down| {
            with_log(|log, t| log.button(t, at, button, down));
            if !down {
                // The window may have been dragged, look where it is now
                unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
            }
        };
        match message as u32 {
            WM_MOUSEMOVE => with_log(|log, t| log.moved(t, at)),
            WM_LBUTTONDOWN => button(Button::Left, true),
            WM_LBUTTONUP => button(Button::Left, false),
            WM_RBUTTONDOWN => button(Button::Right, true),
            WM_RBUTTONUP => button(Button::Right, false),
            WM_MBUTTONDOWN => button(Button::Middle, true),
            WM_MBUTTONUP => button(Button::Middle, false),
            WM_XBUTTONDOWN => button(side, true),
            WM_XBUTTONUP => button(side, false),
            WM_MOUSEWHEEL => with_log(|log, t| log.wheel(t, at, high as i16 as i32, false)),
            WM_MOUSEHWHEEL => with_log(|log, t| log.wheel(t, at, high as i16 as i32, true)),
            _ => {}
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn key_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let k = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && k.dwExtraInfo != OUR_INPUT {
        with_log(|log, t| log.key(t, win::hooked_key(k), k.flags & LLKHF_UP == 0));
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

/// The wait before the stop hotkey matters when the macro repeats, so a mouse move that goes nowhere holds it
fn keep_end(steps: &mut Vec<Step>, end: u64) {
    let wait = end.saturating_sub(steps.iter().map(|s| s.wait).sum());
    if steps.is_empty() || wait == 0 {
        return;
    }
    let last = steps.iter().rev().map(|s| s.action).find(|a| matches!(a, Action::Move { .. } | Action::MoveBy { .. }));
    let action = last.filter(|a| matches!(a, Action::Move { .. })).unwrap_or(Action::MoveBy { dx: 0, dy: 0 });
    steps.push(Step { wait, action });
}

/// A key that is down, and the step that pressed it unless it is left out
struct Held {
    key: Key,
    step: Option<usize>,
}

/// Turns what the hooks see into steps. No Windows calls, so it can be tested on plain data.
struct Log {
    ignore: Vec<Hotkey>,
    /// Microseconds since the start. None was removed again.
    steps: Vec<(u64, Option<Action>)>,
    count: Arc<AtomicUsize>,
    origin: (i32, i32),
    /// Where the recording has put the cursor, if that is known
    cursor: Option<(i32, i32)>,
    keys: Vec<Held>,
    buttons: Vec<Button>,
    /// A game hides or locks the cursor
    captured: bool,
    /// Right button as raw input sees it, which runs slightly behind the hooks
    raw_right: bool,
    /// The mouse only reports positions, as in remote desktop
    absolute: bool,
    /// Step of a right release that raw input has not reached yet
    right_release: Option<usize>,
}

impl Log {
    fn new(ignore: Vec<Hotkey>, count: Arc<AtomicUsize>) -> Log {
        Log {
            ignore,
            // shortcut: growing past this copies the list inside a hook (10 ms or so), use chunks if anyone notices
            steps: Vec::with_capacity(1 << 20),
            count,
            origin: (0, 0),
            cursor: None,
            keys: Vec::new(),
            buttons: Vec::new(),
            captured: false,
            raw_right: false,
            absolute: false,
            right_release: None,
        }
    }

    fn push(&mut self, t: u64, action: Action) -> usize {
        self.steps.push((t, Some(action)));
        self.count.fetch_add(1, Relaxed);
        self.steps.len() - 1
    }

    fn take(&mut self, step: usize) -> Option<Action> {
        self.count.fetch_sub(1, Relaxed);
        self.steps[step].1.take()
    }

    /// Keys held since before the start are not part of the recording
    fn already_down(&mut self, keys: Vec<u16>) {
        self.keys.extend(keys.into_iter().map(|vk| Held { key: Key { scan: 0, extended: false, vk }, step: None }));
    }

    /// While a button is down the window may be dragged along, so keep measuring from where it was
    fn set_origin(&mut self, place: Option<win::Place>) {
        if let Some(place) = place
            && self.buttons.is_empty()
            && self.origin != (place.x, place.y)
        {
            self.origin = (place.x, place.y);
            self.cursor = None;
        }
    }

    fn key(&mut self, t: u64, key: Key, down: bool) {
        // With Num Lock on, Windows lets go of Shift and presses it again around numpad keys. Playing the key does the same.
        if matches!(key.scan, 0x22a | 0x236) {
            return;
        }
        // Keys without a scan code can only be told apart by their virtual key
        let same = |h: &Held| {
            if h.key.scan == 0 || key.scan == 0 {
                h.key.vk == key.vk
            } else {
                (h.key.scan, h.key.extended) == (key.scan, key.extended)
            }
        };
        let held = self.keys.iter().position(same);
        if !down {
            if let Some(held) = held
                && let Held { key, step: Some(_) } = self.keys.remove(held)
            {
                self.push(t, Action::Key { key, down: false });
            }
            return;
        }
        if held.is_some() {
            return;
        }
        let is_hotkey = !self.keys.iter().any(|h| matches!(h.key.vk, VK_LWIN | VK_RWIN))
            && self.ignore.contains(&win::with_modifiers(key.vk, self.keys.iter().map(|h| h.key.vk)));
        if is_hotkey {
            self.drop_modifiers();
        }
        // Windows adds a left ctrl with this scan code to AltGr by itself, also when we play AltGr
        let step = if is_hotkey || key.scan == 0x21d { None } else { Some(self.push(t, Action::Key { key, down })) };
        self.keys.push(Held { key, step });
    }

    /// Takes held modifiers out again, unless something else was pressed with them
    fn drop_modifiers(&mut self) {
        for i in 0..self.keys.len() {
            let Held { key, step: Some(step) } = self.keys[i] else { continue };
            let used = self.steps[step + 1..].iter().any(|(_, action)| match action {
                Some(Action::Key { key, down: true }) => !win::is_modifier(key.vk),
                Some(Action::Button { down: true, .. } | Action::Wheel { .. }) => true,
                _ => false,
            });
            if win::is_modifier(key.vk) && !used {
                self.take(step);
                self.keys[i].step = None;
            }
        }
    }

    /// True while raw movement counts instead of positions
    fn camera(&self) -> bool {
        !self.absolute && (self.captured || self.buttons.contains(&Button::Right))
    }

    fn moved(&mut self, t: u64, at: (i32, i32)) {
        if !self.camera() && self.cursor != Some(at) {
            self.cursor = Some(at);
            self.push(t, Action::Move { x: at.0 - self.origin.0, y: at.1 - self.origin.1 });
        }
    }

    fn button(&mut self, t: u64, at: (i32, i32), button: Button, down: bool) {
        // Skips the release of a button that was pressed before the start
        if down == self.buttons.contains(&button) {
            return;
        }
        self.moved(t, at);
        let step = self.push(t, Action::Button { button, down });
        if down {
            self.buttons.push(button);
        } else {
            self.buttons.retain(|b| *b != button);
            if button == Button::Right {
                self.right_release = Some(step);
            }
        }
    }

    fn wheel(&mut self, t: u64, at: (i32, i32), delta: i32, sideways: bool) {
        self.moved(t, at);
        self.push(t, Action::Wheel { delta, sideways });
    }

    fn raw_move(&mut self, t: u64, dx: i32, dy: i32, absolute: bool) {
        if absolute || (dx, dy) != (0, 0) {
            self.absolute = absolute;
        }
        if absolute || (dx, dy) == (0, 0) || !(self.captured || self.raw_right) {
            return;
        }
        self.cursor = None;
        let turn = Action::MoveBy { dx, dy };
        if self.raw_right && !self.buttons.contains(&Button::Right) {
            // This movement came before the release the hook already told us about
            if let Some(step) = self.right_release
                && let Some(release) = self.take(step)
            {
                self.push(t, turn);
                self.right_release = Some(self.push(t, release));
            }
        } else {
            self.push(t, turn);
        }
    }

    /// The right button as raw input sees it
    fn raw_button(&mut self, down: bool) {
        self.raw_right = down;
        if !down {
            self.right_release = None;
        }
    }

    fn finish(mut self, t: u64) -> Vec<Step> {
        for held in std::mem::take(&mut self.keys) {
            if held.step.is_some() {
                self.push(t, Action::Key { key: held.key, down: false });
            }
        }
        for button in std::mem::take(&mut self.buttons) {
            self.push(t, Action::Button { button, down: false });
        }
        let mut last = 0;
        let steps = self.steps.iter().filter_map(|&(t, action)| {
            let step = Step { wait: t - last, action: action? };
            last = t;
            Some(step)
        });
        steps.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::win::testing::*;

    const F6: u16 = VK_F6;
    fn log(ignore: &[Hotkey]) -> Log {
        Log::new(ignore.to_vec(), Arc::default())
    }
    fn hotkey(vk: u16, ctrl: bool, shift: bool) -> Hotkey {
        Hotkey { vk, ctrl, alt: false, shift }
    }
    fn k(vk: u16) -> Key {
        Key { scan: vk + 100, extended: false, vk }
    }
    fn press(vk: u16) -> Action {
        Action::Key { key: k(vk), down: true }
    }
    fn lift(vk: u16) -> Action {
        Action::Key { key: k(vk), down: false }
    }
    fn click(button: Button, down: bool) -> Action {
        Action::Button { button, down }
    }
    /// Steps as (time since start, action)
    fn done(log: Log, t: u64) -> Vec<(u64, Action)> {
        let count = log.count.clone();
        let mut time = 0;
        let steps: Vec<_> = log.finish(t).iter().map(|s| { time += s.wait; (time, s.action) }).collect();
        assert_eq!(steps.len(), count.load(Relaxed));
        steps
    }

    /// Presses F13 and F14, and holds the cursor in place for a moment
    #[test]
    #[ignore]
    fn records_real_input() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::UI::WindowsAndMessaging::ClipCursor;
        let _pixels = win::real_pixels();
        let per_micro = cycles_per_micro();
        let start = || Recorder::start(RecordOptions { follow_window: false, ignore: vec![] }).unwrap();

        let r = start();
        let thread = r.thread.as_ref().unwrap().as_raw_handle();
        let before = cycles(thread);
        for i in 0..1000 {
            send_foreign(key(if i / 2 % 2 == 0 { F13 } else { F14 }, i % 2 == 0));
            if i % 20 == 0 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        let used = (cycles(thread) - before) as f64 / per_micro;
        let count = r.count();
        let m = r.stop();
        let ours = |s: &&Step| matches!(s.action, Action::Key { key, .. } if key == F13 || key == F14);
        assert_eq!(m.steps.iter().filter(ours).count(), 1000);
        println!("1000 key events: {used:.0} us of CPU, {count} steps counted, {} saved", m.steps.len());

        // Small moves, there and back
        let r = start();
        let thread = r.thread.as_ref().unwrap().as_raw_handle();
        let before = cycles(thread);
        for i in 0..1000 {
            let d = if i % 2 == 0 { 1 } else { -1 };
            send_foreign(Action::MoveBy { dx: d, dy: 0 });
            if i % 20 == 0 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        thread::sleep(Duration::from_millis(20));
        let used = (cycles(thread) - before) as f64 / per_micro;
        println!("1000 mouse moves: {used:.0} us of CPU, {} steps", r.stop().steps.len());

        // Cursor locked in place, as games do for the camera
        let r = start();
        let (x, y) = win::cursor();
        unsafe { ClipCursor(&RECT { left: x, top: y, right: x + 1, bottom: y + 1 }) };
        thread::sleep(Duration::from_millis(150));
        let turns = [(5, 0), (-17, 23), (301, -44), (1, 1)];
        for (dx, dy) in turns {
            send_foreign(Action::MoveBy { dx, dy });
            thread::sleep(Duration::from_millis(5));
        }
        unsafe { ClipCursor(null()) };
        let m = r.stop();
        let turned: Vec<_> = m.steps.iter().filter_map(|s| match s.action {
            Action::MoveBy { dx, dy } => Some((dx, dy)),
            _ => None,
        }).collect();
        println!("camera: {:?}", m.steps);
        assert!(turns.iter().all(|t| turned.contains(t)), "{turned:?}");
    }

    /// Shows a small window for a moment
    #[test]
    #[ignore]
    fn looks_behind_our_own_window() {
        let _pixels = win::real_pixels();
        let before = unsafe { GetForegroundWindow() };
        let window = TestWindow::open(false);
        let hwnd = window.hwnd as HWND;
        assert!((0..50).any(|_| {
            thread::sleep(Duration::from_millis(10));
            win::to_front(hwnd)
        }));
        assert_eq!(crate::target::front(), None);
        let r = Recorder::start(RecordOptions { follow_window: true, ignore: vec![] }).unwrap();
        let target = r.stop().target;
        win::to_front(before);
        println!("{target:?}");
        assert_ne!(target.expect("another window").title, "ReTrack test");
    }

    #[test]
    fn repeats_are_dropped_and_held_input_is_released() {
        let mut l = log(&[]);
        for t in [10, 500, 530, 560] {
            l.key(t, k(65), true);
        }
        l.button(600, (5, 6), Button::X2, true);
        assert_eq!(done(l, 900), [
            (10, press(65)),
            (600, Action::Move { x: 5, y: 6 }),
            (600, click(Button::X2, true)),
            (900, lift(65)),
            (900, click(Button::X2, false)),
        ]);
    }

    #[test]
    fn start_and_stop_hotkeys_leave_nothing_behind() {
        let mut l = log(&[hotkey(F6, true, true)]);
        // Still held from starting, F6 repeats
        l.already_down(vec![VK_LCONTROL, VK_LSHIFT, F6]);
        l.key(5, k(F6), true);
        l.key(10, k(F6), false);
        l.key(11, k(VK_LCONTROL), false);
        l.key(12, k(VK_LSHIFT), false);
        l.key(100, k(65), true);
        l.key(200, k(65), false);
        l.key(300, k(VK_LCONTROL), true);
        l.moved(310, (1, 1));
        l.key(320, k(VK_LSHIFT), true);
        l.key(330, k(F6), true);
        assert_eq!(done(l, 340), [(100, press(65)), (200, lift(65)), (310, Action::Move { x: 1, y: 1 })]);
    }

    #[test]
    fn hotkey_pressed_again_without_letting_go_of_ctrl() {
        let mut l = log(&[hotkey(F6, true, false)]);
        l.already_down(vec![VK_LCONTROL, F6]);
        l.key(10, k(F6), false);
        l.key(50, k(F6), true);
        l.key(60, k(F6), false);
        l.key(70, k(VK_LCONTROL), false);
        assert_eq!(done(l, 100), []);
    }

    #[test]
    fn hotkey_in_the_middle_keeps_the_rest() {
        let mut l = log(&[hotkey(F6, true, false)]);
        l.key(10, k(65), true);
        l.key(20, k(VK_LCONTROL), true);
        l.key(30, k(F6), true);
        l.key(40, k(VK_LCONTROL), false);
        l.key(50, k(F6), false);
        l.key(60, k(65), false);
        assert_eq!(done(l, 100), [(10, press(65)), (60, lift(65))]);
    }

    #[test]
    fn modifiers_used_for_something_else_stay() {
        let mut l = log(&[hotkey(F6, true, false)]);
        l.key(10, k(VK_LCONTROL), true);
        l.key(20, k(65), true);
        l.key(30, k(65), false);
        l.key(40, k(F6), true);
        assert_eq!(done(l, 50), [(10, press(VK_LCONTROL)), (20, press(65)), (30, lift(65)), (50, lift(VK_LCONTROL))]);
    }

    #[test]
    fn same_key_with_other_modifiers_is_not_the_hotkey() {
        let mut l = log(&[hotkey(F6, false, false)]);
        l.key(10, k(VK_LSHIFT), true);
        l.key(20, k(F6), true);
        l.key(30, k(F6), false);
        l.key(40, k(VK_LSHIFT), false);
        assert_eq!(done(l, 50).len(), 4);
    }

    #[test]
    fn numpad_does_not_leave_shift_down() {
        let mut l = log(&[]);
        let fake = Key { scan: 0x22a, extended: false, vk: VK_LSHIFT };
        l.key(10, k(VK_LSHIFT), true);
        l.key(20, fake, false);
        l.key(20, k(VK_LEFT), true);
        l.key(30, k(VK_LEFT), false);
        l.key(30, fake, true);
        l.key(40, k(VK_LSHIFT), false);
        assert_eq!(done(l, 50), [(10, press(VK_LSHIFT)), (20, press(VK_LEFT)), (30, lift(VK_LEFT)), (40, lift(VK_LSHIFT))]);
    }

    #[test]
    fn the_wait_at_the_end_is_kept() {
        let step = |wait, action| Step { wait, action };
        let (to, turn) = (Action::Move { x: 3, y: 4 }, Action::MoveBy { dx: 5, dy: 0 });
        let mut steps = vec![step(10, to), step(5, press(65)), step(5, lift(65))];
        keep_end(&mut steps, 5_000);
        assert_eq!(steps.last(), Some(&step(4_980, to)));
        keep_end(&mut steps, 5_000);
        assert_eq!(steps.len(), 4, "nothing left to add");
        let mut steps = vec![step(10, to), step(5, turn)];
        keep_end(&mut steps, 20);
        assert_eq!(steps.last(), Some(&step(5, Action::MoveBy { dx: 0, dy: 0 })), "the old position is not valid after a turn");
        let mut none = vec![];
        keep_end(&mut none, 20);
        assert!(none.is_empty());
    }

    #[test]
    fn altgr_does_not_save_the_ctrl_windows_adds() {
        let mut l = log(&[]);
        let fake = Key { scan: 0x21d, extended: false, vk: VK_LCONTROL };
        l.key(10, fake, true);
        l.key(10, k(VK_RMENU), true);
        l.key(20, fake, false);
        l.key(20, k(VK_RMENU), false);
        assert_eq!(done(l, 50), [(10, press(VK_RMENU)), (20, lift(VK_RMENU))]);
    }

    #[test]
    fn camera_uses_raw_movement_and_nothing_twice() {
        let mut l = log(&[]);
        l.set_origin(Some(win::Place { x: 100, y: 50, width: 10, height: 10 }));
        l.moved(10, (110, 60));
        l.button(20, (110, 60), Button::Right, true);
        // Raw input lags: this one is the movement at 10
        l.raw_move(21, 9, 9, false);
        l.raw_button(true);
        l.moved(30, (113, 60));
        l.raw_move(30, 3, 0, false);
        l.button(40, (110, 60), Button::Right, false);
        // Moved before the release, arrives after it
        l.raw_move(41, 4, -1, false);
        l.raw_button(false);
        l.moved(50, (111, 60));
        l.raw_move(50, 1, 0, false);
        assert_eq!(done(l, 100), [
            (10, Action::Move { x: 10, y: 10 }),
            (20, click(Button::Right, true)),
            (30, Action::MoveBy { dx: 3, dy: 0 }),
            (41, Action::MoveBy { dx: 4, dy: -1 }),
            (41, click(Button::Right, false)),
            (50, Action::Move { x: 11, y: 10 }),
        ]);
    }

    #[test]
    fn right_press_swallowed_by_another_program_changes_nothing() {
        let mut l = log(&[]);
        l.raw_button(true);
        l.raw_move(1, 5, 5, false);
        l.raw_button(false);
        l.button(2, (1, 1), Button::Right, true);
        l.raw_button(true);
        l.button(3, (1, 1), Button::Right, false);
        l.raw_button(false);
        l.raw_button(true);
        l.raw_move(9, 5, 5, false);
        assert_eq!(done(l, 10), [
            (2, Action::Move { x: 1, y: 1 }),
            (2, click(Button::Right, true)),
            (3, click(Button::Right, false)),
        ]);
    }

    #[test]
    fn hidden_cursor_counts_as_camera_and_clicks_find_their_place_after() {
        let mut l = log(&[]);
        l.moved(5, (7, 7));
        l.captured = true;
        l.moved(10, (8, 7));
        l.raw_move(10, 1, 0, false);
        l.button(20, (7, 7), Button::Left, true);
        l.button(21, (7, 7), Button::Left, false);
        l.captured = false;
        l.wheel(30, (7, 7), -120, false);
        assert_eq!(done(l, 100), [
            (5, Action::Move { x: 7, y: 7 }),
            (10, Action::MoveBy { dx: 1, dy: 0 }),
            (20, click(Button::Left, true)),
            (21, click(Button::Left, false)),
            (30, Action::Move { x: 7, y: 7 }),
            (30, Action::Wheel { delta: -120, sideways: false }),
        ]);
    }

    #[test]
    fn remote_desktop_mouse_keeps_positions_in_camera_mode() {
        let mut l = log(&[]);
        l.raw_move(1, 30000, 20000, true);
        l.button(2, (5, 5), Button::Right, true);
        l.raw_button(true);
        l.moved(3, (6, 5));
        l.raw_move(3, 30001, 20000, true);
        assert_eq!(done(l, 9), [
            (2, Action::Move { x: 5, y: 5 }),
            (2, click(Button::Right, true)),
            (3, Action::Move { x: 6, y: 5 }),
            (9, click(Button::Right, false)),
        ]);
    }

    #[test]
    fn dragging_the_window_measures_from_where_it_was() {
        let place = |x| Some(win::Place { x, y: 0, width: 10, height: 10 });
        let mut l = log(&[]);
        l.set_origin(place(100));
        l.button(1, (110, 5), Button::Left, true);
        l.set_origin(place(130));
        l.moved(2, (140, 5));
        l.button(3, (140, 5), Button::Left, false);
        l.set_origin(place(130));
        l.button(4, (140, 5), Button::Left, true);
        let moves: Vec<_> = done(l, 5).into_iter().filter(|s| matches!(s.1, Action::Move { .. })).collect();
        assert_eq!(moves, [
            (1, Action::Move { x: 10, y: 5 }),
            (2, Action::Move { x: 40, y: 5 }),
            (4, Action::Move { x: 10, y: 5 }),
        ]);
    }
}
