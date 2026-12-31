//! Small Windows jobs for our own window.
use std::{ffi::c_void, path::PathBuf, ptr::null_mut};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Our window. Call it on the window's own thread.
pub fn hwnd() -> HWND {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> i32 {
        unsafe {
            // The window toolkit has a second one that counts as visible, but is a tool window
            let helper = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0;
            if helper || IsWindowVisible(h) == 0 && IsIconic(h) == 0 {
                return 1;
            }
            *(out as *mut HWND) = h;
            0
        }
    }
    let mut found: HWND = null_mut();
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(each), &mut found as *mut HWND as LPARAM) };
    found
}

/// The window toolkit asks for raw input it does not need. While it does, Windows hides
/// keys from the recorder whenever our own window is in front.
pub fn no_raw_input() {
    // Page 1: 2 is mouse, 6 is keyboard
    let off = |usage| RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_REMOVE, hwndTarget: null_mut() };
    unsafe { RegisterRawInputDevices([off(2), off(6)].as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32) };
}

/// Lets Windows move the window with the mouse
pub fn drag() {
    unsafe {
        ReleaseCapture();
        PostMessageW(hwnd(), WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
    }
}

/// While true, clicking our window does not take the keyboard away from the game
pub fn no_focus(on: bool) {
    unsafe {
        let h = hwnd();
        let old = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE as isize;
        SetWindowLongPtrW(h, GWL_EXSTYLE, if on { old | flag } else { old & !flag });
    }
}

/// The window that has the keyboard
pub fn front() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

/// True if the user is in another program
pub fn left() -> bool {
    let front = unsafe { GetForegroundWindow() };
    // There is none for a moment while it changes
    !front.is_null() && unsafe { GetWindowThreadProcessId(front, null_mut()) != GetCurrentThreadId() }
}

pub fn to_front(window: isize) {
    unsafe {
        if IsIconic(window as HWND) != 0 {
            // Another program may hang, so do not wait for it
            if window as HWND == hwnd() { ShowWindow(window as HWND, SW_RESTORE) } else { ShowWindowAsync(window as HWND, SW_RESTORE) };
        }
        SetForegroundWindow(window as HWND);
    }
}

/// Gives the keyboard to the window behind ours, so played keys do not land in our own window
pub fn give_focus_away() {
    unsafe {
        let ours = hwnd();
        if ours.is_null() || GetForegroundWindow() != ours {
            return;
        }
        if let Some(behind) = engine::target::front_or_behind() {
            SetForegroundWindow(behind as HWND);
        }
    }
}

/// Free height of the screen our window is on, in real pixels
pub fn room() -> Option<i32> {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd(), MONITOR_DEFAULTTONEAREST), &mut m) } != 0;
    ok.then_some(m.rcWork.bottom - m.rcWork.top)
}

pub fn on_a_screen(x: i32, y: i32) -> bool {
    // A bit inside the corner, so the title can still be grabbed
    !unsafe { MonitorFromPoint(POINT { x: x + 60, y: y + 20 }, MONITOR_DEFAULTTONULL) }.is_null()
}

/// Moves our window back if part of it is outside the screen, for example after it grew
pub fn keep_on_screen() {
    unsafe {
        let h = hwnd();
        let (mut r, mut m) = (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
        if h.is_null() || IsIconic(h) != 0 || GetWindowRect(h, &mut r) == 0 {
            return;
        }
        GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m);
        let s = m.rcWork;
        let x = r.left.min(s.right - (r.right - r.left)).max(s.left);
        let y = r.top.min(s.bottom - (r.bottom - r.top)).max(s.top);
        if (x, y) != (r.left, r.top) {
            SetWindowPos(h, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// False if ReTrack already runs with this folder. Then that one is brought to the front.
pub fn only_one(folder: &str) -> bool {
    let name = format!("ReTrack {}", folder.to_lowercase().replace('\\', "/"));
    unsafe {
        // Kept open until the program ends
        CreateMutexW(null_mut(), 0, wide(&name).as_ptr());
        // Denied: the other one runs as administrator
        if !matches!(GetLastError(), ERROR_ALREADY_EXISTS | ERROR_ACCESS_DENIED) {
            return true;
        }
        let h = FindWindowW(wide("Window Class").as_ptr(), wide("ReTrack").as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
        false
    }
}

/// Shows an error in a box and waits. True if Yes was pressed. Escape does not answer a question.
pub fn error(text: &str, ask: bool) -> bool {
    let buttons = if ask { MB_YESNO } else { MB_OK };
    let style = buttons | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST;
    unsafe { MessageBoxW(hwnd(), wide(text).as_ptr(), wide("ReTrack").as_ptr(), style) == IDYES }
}

/// Asks for a file. Blocks, so call it from its own thread.
pub fn pick_file(owner: isize, start: Option<PathBuf>) -> Option<PathBuf> {
    let filter = wide("ReTrack macros (*.retrack)\0*.retrack\0");
    let title = wide(if start.is_some() { "Open a macro" } else { "Import a macro" });
    let start = start.map(|s| wide(&s.to_string_lossy()));
    let mut path = [0u16; 2048];
    let mut o: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    o.hwndOwner = owner as *mut c_void;
    o.lpstrFilter = filter.as_ptr();
    o.lpstrTitle = title.as_ptr();
    o.lpstrFile = path.as_mut_ptr();
    o.lpstrInitialDir = start.as_ref().map_or(null_mut(), |s| s.as_ptr());
    o.nMaxFile = path.len() as u32;
    o.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
    if unsafe { GetOpenFileNameW(&mut o) } == 0 {
        return None;
    }
    let end = path.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
}
