use crate::model::{Key, Target};
use std::{thread::sleep, time::Duration};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::GetForegroundWindow};

#[path = "win.rs"]
pub(crate) mod win;

/// The window in front, unless it is ours
pub fn front() -> Option<Target> {
    let _pixels = win::real_pixels();
    let hwnd = win::front_window()?;
    (hwnd == unsafe { GetForegroundWindow() }).then(|| win::describe(hwnd))?
}

/// The window in front, or the one behind ours
pub fn front_or_behind() -> Option<isize> {
    win::front_window().map(|h| h as isize)
}

/// Screen position to a position as it is recorded: from the inside corner of the target's window, at the size it had.
/// None if the window is not open or minimized.
pub fn recorded(t: &Target, x: i32, y: i32) -> Option<(i32, i32)> {
    let _pixels = win::real_pixels();
    Some(recorded_at(t, win::place(win::find(t)?)?, x, y))
}

/// The same, when the window is at this place
pub(crate) fn recorded_at(t: &Target, p: win::Place, x: i32, y: i32) -> (i32, i32) {
    scaled((t.width, t.height), p, x, y)
}

/// The same, for a window that had this size
pub(crate) fn scaled(was: (i32, i32), p: win::Place, x: i32, y: i32) -> (i32, i32) {
    let axis = |v: i32, was: i32, is: i32| if was <= 0 || was == is { v } else { (v as f64 * was as f64 / is as f64).round() as i32 };
    (axis(x - p.x, was.0, p.width), axis(y - p.y, was.1, p.height))
}

/// Brings the target's window to the front, at the size it was recorded. False if it is not open.
pub fn focus(t: &Target) -> bool {
    let Some(hwnd) = win::find(t) else { return false };
    // Restoring a minimized window takes a moment
    for _ in 0..50 {
        if win::to_front(hwnd) {
            win::restore_size(hwnd, t.width, t.height);
            break;
        }
        sleep(Duration::from_millis(10));
    }
    true
}

/// Readable key name, for example "Left Shift"
pub fn key_name(key: Key) -> String {
    let name = match key.vk {
        VK_RETURN if key.extended => "Num Enter",
        VK_BACK => "Backspace",
        VK_TAB => "Tab",
        VK_CLEAR => "Clear",
        VK_RETURN => "Enter",
        VK_SHIFT => "Shift",
        VK_CONTROL => "Ctrl",
        VK_MENU => "Alt",
        VK_PAUSE => "Pause",
        VK_CAPITAL => "Caps Lock",
        VK_ESCAPE => "Escape",
        VK_SPACE => "Space",
        VK_PRIOR => "Page Up",
        VK_NEXT => "Page Down",
        VK_END => "End",
        VK_HOME => "Home",
        VK_LEFT => "Left",
        VK_UP => "Up",
        VK_RIGHT => "Right",
        VK_DOWN => "Down",
        VK_SNAPSHOT => "Print Screen",
        VK_INSERT => "Insert",
        VK_DELETE => "Delete",
        VK_LWIN => "Left Windows",
        VK_RWIN => "Right Windows",
        VK_APPS => "Menu",
        VK_MULTIPLY => "Num *",
        VK_ADD => "Num +",
        VK_SUBTRACT => "Num -",
        VK_DECIMAL => "Num .",
        VK_DIVIDE => "Num /",
        VK_NUMLOCK => "Num Lock",
        VK_SCROLL => "Scroll Lock",
        VK_LSHIFT => "Left Shift",
        VK_RSHIFT => "Right Shift",
        VK_LCONTROL => "Left Ctrl",
        VK_RCONTROL => "Right Ctrl",
        VK_LMENU => "Left Alt",
        VK_RMENU => "Right Alt",
        VK_VOLUME_MUTE => "Mute",
        VK_VOLUME_DOWN => "Volume Down",
        VK_VOLUME_UP => "Volume Up",
        VK_MEDIA_NEXT_TRACK => "Next Track",
        VK_MEDIA_PREV_TRACK => "Previous Track",
        VK_MEDIA_STOP => "Stop Media",
        VK_MEDIA_PLAY_PAUSE => "Play/Pause",
        VK_NUMPAD0..=VK_NUMPAD9 => return format!("Num {}", key.vk - VK_NUMPAD0),
        VK_F1..=VK_F24 => return format!("F{}", key.vk - VK_F1 + 1),
        // Letters, digits and signs, as printed on this keyboard. The top bit marks an accent key.
        _ => {
            return match char::from_u32(unsafe { MapVirtualKeyW(key.vk as u32, MAPVK_VK_TO_CHAR) } & 0xffff) {
                Some(c) if c > ' ' => c.to_uppercase().to_string(),
                _ => format!("Key {}", key.vk),
            };
        }
    };
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_programs_are_not_open() {
        let t = Target { exe: "no-such-program.exe".into(), title: String::new(), width: 1, height: 1 };
        assert_eq!(recorded(&t, 0, 0), None);
        assert!(!focus(&t));
    }

    #[test]
    fn names() {
        let name = |vk, extended| key_name(Key { scan: 0, extended, vk });
        assert_eq!(name(VK_LSHIFT, false), "Left Shift");
        assert_eq!(name(VK_RETURN, true), "Num Enter");
        assert_eq!(name(b'A' as u16, false), "A");
        assert_eq!(name(b'5' as u16, false), "5");
        assert_eq!(name(0xe8, false), "Key 232");
    }

    /// Reads the real windows, changes nothing
    #[test]
    #[ignore]
    fn finds_the_front_window_again() {
        let t = front().expect("a normal window in front");
        println!("{t:?} at {:?}", recorded(&t, 0, 0));
        assert!(recorded(&t, 0, 0).is_some());
    }
}
