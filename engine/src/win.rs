//! Small wrappers around Windows shared by the input files.
use crate::model::{Action, Button, Hotkey, Key, OUR_INPUT, Target};
use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow}, System::LibraryLoader::GetModuleHandleW, System::Threading::*,
    UI::HiDpi::*, UI::Input::KeyboardAndMouse::*, UI::WindowsAndMessaging::*,
};

#[link(name = "dwmapi", kind = "raw-dylib")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut c_void, size: u32) -> i32;
}
const DWMWA_CLOAKED: u32 = 14;

/// Makes this thread see real pixels until dropped
pub struct RealPixels(DPI_AWARENESS_CONTEXT);

pub fn real_pixels() -> RealPixels {
    RealPixels(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
}

impl Drop for RealPixels {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

pub fn top_priority() {
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
}

/// For longer work, so it does not hold up other programs
pub fn normal_priority() {
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
}

/// A flag threads can sleep on
pub struct Event(OwnedHandle);

impl Event {
    /// stays_on: once set it wakes everyone from then on, else it wakes one sleeper and resets
    pub fn new(stays_on: bool) -> Event {
        let handle = unsafe { CreateEventW(null(), stays_on as i32, 0, null()) };
        assert!(!handle.is_null(), "CreateEventW: {}", io::Error::last_os_error());
        Event(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
    pub fn set(&self) {
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
    pub fn wait(&self) {
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) };
    }
}

/// Precise sleeping that an event can cut short
pub struct Sleeper(OwnedHandle);

impl Sleeper {
    pub fn new() -> Sleeper {
        let create = |flags| unsafe { CreateWaitableTimerExW(null(), null(), flags, TIMER_ALL_ACCESS) };
        let mut handle = create(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION);
        // Windows before 1803 only has the normal timer
        if handle.is_null() {
            handle = create(0);
        }
        assert!(!handle.is_null(), "CreateWaitableTimerExW: {}", io::Error::last_os_error());
        Sleeper(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
    /// True if the event woke it before the time was over
    pub fn sleep(&self, time: Duration, wake: &Event) -> bool {
        // Negative means from now, in units of 100 ns
        let due = -((time.as_nanos() / 100).min(864_000_000_000) as i64);
        let handles = [wake.0.as_raw_handle(), self.0.as_raw_handle()];
        unsafe {
            SetWaitableTimer(handles[1], &due, 0, None, null(), 0);
            WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) == WAIT_OBJECT_0
        }
    }
}

/// A low level hook, removed when dropped. Calls arrive on this thread's message loop.
pub struct Hook(HHOOK);

pub fn hook(kind: WINDOWS_HOOK_ID, callback: HOOKPROC) -> io::Result<Hook> {
    let hook = unsafe { SetWindowsHookExW(kind, callback, GetModuleHandleW(null()), 0) };
    if hook.is_null() { Err(io::Error::last_os_error()) } else { Ok(Hook(hook)) }
}

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

pub fn hooked_key(k: &KBDLLHOOKSTRUCT) -> Key {
    Key { scan: k.scanCode as u16, extended: k.flags & LLKHF_EXTENDED != 0, vk: k.vkCode as u16 }
}

/// Every modifier key, except Windows
pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, VK_SHIFT..=VK_MENU | VK_LSHIFT..=VK_RMENU)
}

/// The hotkey you get by pressing this key while the others are down
pub fn with_modifiers(vk: u16, held: impl Iterator<Item = u16>) -> Hotkey {
    let mut key = Hotkey { vk, ctrl: false, alt: false, shift: false };
    for vk in held {
        match vk {
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => key.ctrl = true,
            VK_MENU | VK_LMENU | VK_RMENU => key.alt = true,
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => key.shift = true,
            _ => {}
        }
    }
    key
}

/// Keyboard keys that are down right now
pub fn keys_down() -> Vec<u16> {
    // 1 to 6 are mouse buttons, 16 to 18 repeat the left and right modifiers
    (7..=254u16)
        .filter(|vk| !(VK_SHIFT..=VK_MENU).contains(vk) && unsafe { GetAsyncKeyState(*vk as i32) } < 0)
        .collect()
}

/// Where a pixel is on SendInput's 0 to 65535 scale. Aims at the middle of the pixel so rounding cannot miss it.
fn absolute(pixel: i32, start: i32, size: i32) -> i32 {
    let size = size.max(1) as i64;
    let pixel = (pixel as i64 - start as i64).clamp(0, size - 1);
    ((pixel * 65536 + 32768) / size) as i32
}

/// Move is a screen position here
pub fn input(action: Action) -> INPUT {
    let mouse = |dx, dy, data: i32, flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: OUR_INPUT },
        },
    };
    let metric = |index| unsafe { GetSystemMetrics(index) };
    match action {
        Action::Move { x, y } => mouse(
            absolute(x, metric(SM_XVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN)),
            absolute(y, metric(SM_YVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN)),
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ),
        Action::MoveBy { dx, dy } => mouse(dx, dy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE),
        Action::Wheel { delta, sideways } => {
            mouse(0, 0, delta, if sideways { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL })
        }
        Action::Button { button, down } => {
            // SendInput means the physical button, so undo a left handed swap
            let button = match button {
                Button::Left if metric(SM_SWAPBUTTON) != 0 => Button::Right,
                Button::Right if metric(SM_SWAPBUTTON) != 0 => Button::Left,
                other => other,
            };
            let (press, release, data) = match button {
                Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                Button::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                Button::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            };
            mouse(0, 0, data, if down { press } else { release })
        }
        // Nothing to send, so an empty movement
        Action::Watch(_) => mouse(0, 0, 0, MOUSEEVENTF_MOVE),
        Action::Key { key, down } => {
            // Text from the emoji panel or touch keyboard, with the letter where other keys have their scan code
            let text = key.vk == VK_PACKET;
            // These two share a scan code, and some software keys have none
            let by_vk = key.scan == 0 || matches!(key.vk, VK_PAUSE | VK_NUMLOCK);
            let mut flags = if text { KEYEVENTF_UNICODE } else if by_vk { 0 } else { KEYEVENTF_SCANCODE };
            // Hooks call right shift extended, but sending it that way does nothing
            if key.extended && key.vk != VK_RSHIFT {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT { wVk: if text { 0 } else { key.vk }, wScan: key.scan, dwFlags: flags, time: 0, dwExtraInfo: OUR_INPUT },
                },
            }
        }
    }
}

/// False if Windows refused it
pub fn send(inputs: &[INPUT]) -> bool {
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

pub fn is_ours(hwnd: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid == std::process::id()
}

fn exe(hwnd: HWND) -> Option<String> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len) };
    let path = String::from_utf16_lossy(&path[..len as usize]);
    (ok != 0).then(|| path.rsplit('\\').next().unwrap_or_default().to_string())
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..len as usize])
}

/// A window a person would call a window: no overlays, tool windows, desktop or hidden store apps
/// Counts as visible, but Windows does not show it, such as a sleeping store app
fn cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4) };
    cloaked != 0
}

fn is_normal(hwnd: HWND) -> bool {
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        IsWindowVisible(hwnd) != 0
            && !cloaked(hwnd)
            && style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) == 0
            && hwnd != GetShellWindow()
            && !title(hwnd).is_empty()
    }
}

/// Inside area of a window on the screen
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// None if the window is closed, hidden or minimized
pub fn place(hwnd: HWND) -> Option<Place> {
    let mut corner = POINT::default();
    let mut size = RECT::default();
    let ok = unsafe {
        IsWindowVisible(hwnd) != 0
            && IsIconic(hwnd) == 0
            && ClientToScreen(hwnd, &mut corner) != 0
            && GetClientRect(hwnd, &mut size) != 0
    };
    (ok && size.right > 0 && size.bottom > 0)
        .then_some(Place { x: corner.x, y: corner.y, width: size.right, height: size.bottom })
}

/// Gives the inside of a window this size again, because many games do not grow their menus evenly with the window.
/// Waits until it is done. Leaves it alone if it cannot be resized or would not fit on its monitor.
pub fn restore_size(hwnd: HWND, width: i32, height: i32) {
    let is_right = || place(hwnd).is_some_and(|p| (p.width, p.height) == (width, height));
    let wait = || (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        is_right()
    });
    unsafe {
        if width <= 0 || height <= 0 || is_right() || GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME == 0 {
            return;
        }
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor);
        let work = monitor.rcWork;
        if width > work.right - work.left || height > work.bottom - work.top {
            return;
        }
        // As wide as the monitor, so it was probably maximized
        let mut done = false;
        if width == work.right - work.left && IsZoomed(hwnd) == 0 {
            ShowWindowAsync(hwnd, SW_MAXIMIZE);
            done = wait();
        }
        if !done {
            if IsZoomed(hwnd) != 0 {
                ShowWindowAsync(hwnd, SW_RESTORE);
                wait();
            }
            let (mut outer, mut inner) = (RECT::default(), RECT::default());
            GetWindowRect(hwnd, &mut outer);
            GetClientRect(hwnd, &mut inner);
            let (w, h) = (outer.right - outer.left - inner.right + width, outer.bottom - outer.top - inner.bottom + height);
            let x = outer.left.min(work.right - w).max(work.left);
            let y = outer.top.min(work.bottom - h).max(work.top);
            SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            wait();
        }
    }
    // The program has to draw itself at the new size
    std::thread::sleep(Duration::from_millis(500));
}

/// All monitors together
pub fn screen() -> Place {
    let metric = |index| unsafe { GetSystemMetrics(index) };
    Place {
        x: metric(SM_XVIRTUALSCREEN),
        y: metric(SM_YVIRTUALSCREEN),
        width: metric(SM_CXVIRTUALSCREEN),
        height: metric(SM_CYVIRTUALSCREEN),
    }
}

pub fn describe(hwnd: HWND) -> Option<Target> {
    let place = place(hwnd)?;
    Some(Target { exe: exe(hwnd)?, title: title(hwnd), width: place.width, height: place.height })
}

/// The window in front. If that is ours, the next one behind it.
pub fn front_window() -> Option<HWND> {
    let mut hwnd = unsafe { GetForegroundWindow() };
    if is_ours(hwnd) {
        while !hwnd.is_null() && (is_ours(hwnd) || !is_normal(hwnd) || place(hwnd).is_none()) {
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
    }
    (!hwnd.is_null() && is_normal(hwnd)).then_some(hwnd)
}

/// The open window that fits best, minimized ones too
pub fn find(target: &Target) -> Option<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> i32 {
        unsafe { (*(list as *mut Vec<HWND>)).push(hwnd) };
        1
    }
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &raw mut windows as LPARAM) };
    windows.retain(|w| is_normal(*w) && exe(*w).is_some_and(|e| e.eq_ignore_ascii_case(&target.exe)));
    windows.iter().find(|w| title(**w) == target.title).or(windows.first()).copied()
}

/// One try at bringing a window to the front. True once it is there and not minimized.
pub fn to_front(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        } else if GetForegroundWindow() != hwnd {
            // Windows only lets the program with the latest input change the front window, so send an empty one
            send(&[input(Action::MoveBy { dx: 0, dy: 0 })]);
            SetForegroundWindow(hwnd);
        }
        GetForegroundWindow() == hwnd && IsIconic(hwnd) == 0
    }
}

/// The same, but a few pixels past the edge are fine, as fast mouse movements end there
pub fn near_a_monitor(x: i32, y: i32) -> bool {
    let near = RECT { left: x.saturating_sub(8), top: y.saturating_sub(8), right: x.saturating_add(9), bottom: y.saturating_add(9) };
    unsafe { !MonitorFromRect(&near, MONITOR_DEFAULTTONULL).is_null() }
}

/// False if that monitor was unplugged
pub fn on_a_monitor(x: i32, y: i32) -> bool {
    unsafe { !MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL).is_null() }
}

fn shows_at(hwnd: HWND, x: i32, y: i32) -> bool {
    let mut r = RECT::default();
    unsafe {
        IsWindowVisible(hwnd) != 0
            && !cloaked(hwnd)
            && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT == 0
            && GetWindowRect(hwnd, &mut r) != 0
            && (r.left..r.right).contains(&x)
            && (r.top..r.bottom).contains(&y)
    }
}

/// Windows of other programs that lie over this place, which is the inside of the window
pub fn windows_over(hwnd: HWND, p: Place) -> Vec<Place> {
    let owner = |hwnd| {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    };
    let mut over: Vec<HWND> = vec![];
    // shortcut: looks every 16 pixels, so it misses a window smaller than that
    for y in (0..p.height).step_by(16) {
        for x in (0..p.width).step_by(16) {
            let mut top = unsafe { GetAncestor(window_at(p.x + x, p.y + y), GA_ROOT) };
            // Ours is taken out of the picture, so what lies under it counts
            while !top.is_null() && (is_ours(top) || !shows_at(top, p.x + x, p.y + y)) {
                top = unsafe { GetWindow(top, GW_HWNDNEXT) };
            }
            if !top.is_null() && top != hwnd && !over.contains(&top) && owner(top) != owner(hwnd) {
                over.push(top);
            }
        }
    }
    over.into_iter().filter_map(|w| {
        let mut r = RECT::default();
        (unsafe { GetWindowRect(w, &mut r) } != 0).then_some(Place { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top })
    }).collect()
}

pub fn window_at(x: i32, y: i32) -> HWND {
    unsafe { WindowFromPoint(POINT { x, y }) }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// True if a game hides the cursor or locks it in place
pub fn cursor_captured() -> bool {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    let mut clip = RECT::default();
    unsafe {
        let hidden = GetCursorInfo(&mut info) != 0
            && info.flags != CURSOR_SUPPRESSED
            && (info.flags & CURSOR_SHOWING == 0 || info.hCursor == null_mut());
        let locked = GetClipCursor(&mut clip) != 0 && clip.right - clip.left <= 16 && clip.bottom - clip.top <= 16;
        hidden || locked
    }
}

/// Shared by the tests that use the real PC
#[cfg(test)]
pub mod testing {
    use super::*;
    use std::{cell::RefCell, sync::mpsc, thread, time::Instant};
    use windows_sys::w;

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
    }

    pub const F13: Key = Key { scan: 0x64, extended: false, vk: VK_F13 };
    pub const F14: Key = Key { scan: 0x65, extended: false, vk: VK_F14 };

    pub fn key(key: Key, down: bool) -> Action {
        Action::Key { key, down }
    }

    /// Input that does not look like ours, so a recorder accepts it
    pub fn send_foreign(action: Action) {
        let mut input = input(action);
        if input.r#type == INPUT_MOUSE { input.Anonymous.mi.dwExtraInfo = 1 } else { input.Anonymous.ki.dwExtraInfo = 1 }
        assert!(send(&[input]));
    }

    pub fn cycles(thread: HANDLE) -> u64 {
        let mut cycles = 0;
        unsafe { QueryThreadCycleTime(thread, &mut cycles) };
        cycles
    }

    /// CPU cycles in one microsecond of work
    pub fn cycles_per_micro() -> f64 {
        let (before, start) = (cycles(unsafe { GetCurrentThread() }), Instant::now());
        while start.elapsed() < Duration::from_millis(50) {}
        (cycles(unsafe { GetCurrentThread() }) - before) as f64 / 50_000.0
    }

    thread_local! {
        static SEEN: RefCell<Vec<(Instant, u16, bool)>> = const { RefCell::new(Vec::new()) };
    }

    /// Notes when the keys we send arrive
    pub struct KeyWatch(u32, thread::JoinHandle<Vec<(Instant, u16, bool)>>);

    impl KeyWatch {
        pub fn start() -> KeyWatch {
            unsafe extern "system" fn seen(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
                let k = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
                if k.dwExtraInfo == OUR_INPUT {
                    SEEN.with_borrow_mut(|s| s.push((Instant::now(), k.vkCode as u16, k.flags & LLKHF_UP == 0)));
                }
                unsafe { CallNextHookEx(null_mut(), code, message, data) }
            }
            let (ready, is_ready) = mpsc::channel();
            let thread = thread::spawn(move || {
                top_priority();
                let _hook = hook(WH_KEYBOARD_LL, Some(seen)).unwrap();
                let mut msg = MSG::default();
                unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
                ready.send(unsafe { GetCurrentThreadId() }).unwrap();
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {}
                SEEN.take()
            });
            KeyWatch(is_ready.recv().unwrap(), thread)
        }
        pub fn stop(self) -> Vec<(Instant, u16, bool)> {
            unsafe { PostThreadMessageW(self.0, WM_QUIT, 0, 0) };
            self.1.join().unwrap()
        }
    }

    /// A small real window with its own thread. Raw mouse movement we sent goes to the channel.
    pub struct TestWindow {
        pub hwnd: usize,
        pub raw: mpsc::Receiver<(i32, i32)>,
        thread: Option<thread::JoinHandle<()>>,
        thread_id: u32,
    }

    impl TestWindow {
        pub fn open(raw_input: bool) -> TestWindow {
            use windows_sys::Win32::UI::Input::*;
            let (ready, is_ready) = mpsc::channel();
            let (send_raw, raw) = mpsc::channel();
            let thread = thread::spawn(move || unsafe {
                let _pixels = real_pixels();
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST, w!("STATIC"), w!("ReTrack test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    40, 40, 260, 120, null_mut(), null_mut(), null_mut(), null(),
                );
                if raw_input {
                    let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
                    assert!(RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0);
                }
                ready.send((hwnd as usize, GetCurrentThreadId())).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.message == WM_INPUT {
                        let mut raw = RAWINPUT::default();
                        let mut size = size_of::<RAWINPUT>() as u32;
                        GetRawInputData(
                            msg.lParam as HRAWINPUT, RID_INPUT, (&raw mut raw).cast(), &mut size,
                            size_of::<RAWINPUTHEADER>() as u32,
                        );
                        let mouse = raw.data.mouse;
                        if mouse.ulExtraInformation as usize == OUR_INPUT {
                            let _ = send_raw.send((mouse.lLastX, mouse.lLastY));
                        }
                    }
                    DispatchMessageW(&msg);
                }
                DestroyWindow(hwnd);
            });
            let (hwnd, thread_id) = is_ready.recv().unwrap();
            TestWindow { hwnd, raw, thread: Some(thread), thread_id }
        }
        pub fn close(&mut self) {
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_lands_on_the_exact_pixel() {
        // One screen, two screens with one on the left, and an odd size
        for (start, size) in [(0, 1920), (-1920, 4480), (-1366, 3286), (0, 1), (-3840, 15360)] {
            for pixel in start..start + size {
                let back = (absolute(pixel, start, size) as i64 * size as i64 / 65536) as i32 + start;
                assert_eq!(back, pixel);
            }
        }
        assert_eq!(absolute(-50, 0, 1920), absolute(0, 0, 1920));
        assert_eq!(absolute(5000, 0, 1920), absolute(1919, 0, 1920));
    }

    /// Which virtual key Windows turns our scan code into
    #[test]
    fn text_without_a_key_is_sent_as_text() {
        for down in [true, false] {
            let key = Key { scan: '=' as u16, extended: false, vk: VK_PACKET };
            let sent = unsafe { input(Action::Key { key, down }).Anonymous.ki };
            assert_eq!((sent.wVk, sent.wScan), (0, '=' as u16));
            assert_eq!(sent.dwFlags, KEYEVENTF_UNICODE | if down { 0 } else { KEYEVENTF_KEYUP });
        }
    }

    #[test]
    fn places_outside_every_monitor() {
        let s = screen();
        assert!(!on_a_monitor(s.x - 100, s.y) && !on_a_monitor(s.x, s.y + s.height + 100));
        assert!(on_a_monitor(0, 0), "the main monitor starts here");
        assert!(near_a_monitor(s.x + s.width + 5, 5) || !near_a_monitor(s.x + s.width - 5, 5));
        assert!(!near_a_monitor(s.x - 100, s.y) && near_a_monitor(5, 5));
    }

    #[test]
    fn every_key_is_sent_as_itself() {
        for vk in 7..=254u16 {
            let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
            if scan == 0 || (VK_SHIFT..=VK_MENU).contains(&vk) {
                continue;
            }
            // Hooks report right shift and num lock as extended
            let extended = scan > 0xff || matches!(vk, VK_RSHIFT | VK_NUMLOCK);
            let key = Key { scan: (scan & 0xff) as u16, extended, vk };
            let sent = unsafe { input(Action::Key { key, down: true }).Anonymous.ki };
            if sent.dwFlags & KEYEVENTF_SCANCODE == 0 {
                assert_eq!(sent.wVk, vk);
                continue;
            }
            let prefix = if sent.dwFlags & KEYEVENTF_EXTENDEDKEY != 0 { 0xe000 } else { 0 };
            let back = unsafe { MapVirtualKeyW(sent.wScan as u32 | prefix, MAPVK_VSC_TO_VK_EX) };
            let code = |vk: u32| unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            assert_eq!(code(back), scan, "vk {vk:#x} scan {scan:#x} came back as {back:#x}");
        }
    }
}
