use crate::{
    model::{Action, Hotkey, Key, Macro},
    target::{key_name, win},
};
use std::{
    ptr::null_mut,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

type Keys = Vec<Option<Hotkey>>;

enum Order {
    Set(Keys),
    /// Positions, each with modifiers that also count
    WithHeld(Vec<(usize, u32)>),
}

/// The same hotkey with more modifiers has its position plus this times the modifiers as its id
const MORE: usize = 64;

pub struct Hotkeys {
    /// Sends the new keys and gets the taken ones back
    line: Mutex<(Sender<Order>, Receiver<Vec<usize>>)>,
    current: Arc<Mutex<Keys>>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Hotkeys {
    /// on_press gets the position of the hotkey in the list, on the hotkey thread
    pub fn start(on_press: impl Fn(usize) + Send + 'static) -> Hotkeys {
        let (send_orders, orders) = mpsc::channel::<Order>();
        let (send_taken, taken) = mpsc::channel();
        let (ready, is_ready) = mpsc::channel();
        let current = Arc::new(Mutex::new(Keys::new()));
        let keys = current.clone();
        let thread = thread::spawn(move || {
            let mut msg = MSG::default();
            unsafe {
                // Gives this thread a message queue before anyone posts to it
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                let _ = ready.send(GetCurrentThreadId());
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    match msg.message {
                        WM_HOTKEY => on_press(msg.wParam % MORE),
                        WM_APP => {
                            if let Ok(order) = orders.try_recv() {
                                let _ = send_taken.send(carry_out(&keys, order));
                            }
                        }
                        _ => {}
                    }
                }
            }
            register(&keys, vec![]);
        });
        let thread_id = is_ready.recv().expect("hotkey thread");
        Hotkeys { line: Mutex::new((send_orders, taken)), current, thread_id, thread: Some(thread) }
    }
    /// Replaces every hotkey. None is unused. Returns the positions another program already uses.
    pub fn set(&self, keys: &[Option<Hotkey>]) -> Vec<usize> {
        self.order(Order::Set(keys.to_vec()))
    }
    /// Makes the hotkeys at these positions also work while this macro holds Shift, Ctrl, Alt or Windows
    pub fn with_held(&self, positions: &[usize], m: &Macro) {
        let more = more_modifiers(&self.current.lock().unwrap(), positions, m);
        self.order(Order::WithHeld(more));
    }
    /// Makes the hotkeys at these positions also work while the user holds Shift or Ctrl
    pub fn with_shift_and_ctrl(&self, positions: &[usize]) {
        let more = positions.iter().flat_map(|&i| shift_and_ctrl(&self.current.lock().unwrap(), i)).collect();
        self.order(Order::WithHeld(more));
    }
    pub fn without_held(&self) {
        self.order(Order::WithHeld(vec![]));
    }
    fn order(&self, order: Order) -> Vec<usize> {
        // From inside on_press we are already on the right thread
        if self.thread_id == unsafe { GetCurrentThreadId() } {
            return carry_out(&self.current, order);
        }
        let line = self.line.lock().unwrap();
        let _ = line.0.send(order);
        unsafe { PostThreadMessageW(self.thread_id, WM_APP, 0, 0) };
        line.1.recv().unwrap_or_default()
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if self.thread_id != unsafe { GetCurrentThreadId() }
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

/// Hotkeys belong to the thread that registers them, so this must run on the hotkey thread
fn carry_out(current: &Mutex<Keys>, order: Order) -> Vec<usize> {
    match order {
        Order::Set(keys) => register(current, keys),
        Order::WithHeld(more) => {
            with_held(&current.lock().unwrap(), &more);
            vec![]
        }
    }
}

fn modifiers(key: &Hotkey) -> u32 {
    [(key.ctrl, MOD_CONTROL), (key.alt, MOD_ALT), (key.shift, MOD_SHIFT)].iter().filter(|m| m.0).map(|m| m.1).sum()
}

/// The first of these hotkeys that the macro presses itself
pub fn played(keys: &[Option<Hotkey>], positions: &[usize], m: &Macro) -> Option<usize> {
    let played = sets_and_played(m).1;
    positions.iter().copied().find(|&id| keys.get(id).copied().flatten().is_some_and(|k| played.contains(&(k.vk, modifiers(&k)))))
}

/// The modifiers a macro holds, and its other keys with those they are pressed with
fn sets_and_played(m: &Macro) -> (Vec<(u16, u32)>, Vec<(u16, u32)>) {
    let (mut held, mut sets, mut played) = (Vec::new(), Vec::new(), Vec::new());
    for step in &m.steps {
        let Action::Key { key: Key { vk, .. }, down } = step.action else { continue };
        let is_win = |vk: &u16| matches!(*vk, VK_LWIN | VK_RWIN);
        let modifier = win::is_modifier(vk) || is_win(&vk);
        if modifier {
            held.retain(|h| *h != vk);
            if down {
                held.push(vk);
            }
        }
        let mut now = modifiers(&win::with_modifiers(0, held.iter().copied()));
        if held.iter().any(is_win) {
            now |= MOD_WIN;
        }
        let (list, item) = if modifier { (&mut sets, (0, now)) } else { (&mut played, (vk, now)) };
        // Letting go of one modifier can leave another
        if (down || modifier) && !list.contains(&item) {
            list.push(item);
        }
    }
    (sets, played)
}

/// The modifiers these hotkeys have while the macro holds some of its own
fn more_modifiers(keys: &[Option<Hotkey>], positions: &[usize], m: &Macro) -> Vec<(usize, u32)> {
    let (sets, played) = sets_and_played(m);
    let mut more = Vec::new();
    for &id in positions {
        let Some(Some(key)) = keys.get(id) else { continue };
        let own = modifiers(key);
        for all in sets.iter().map(|(_, set)| set | own) {
            let other_hotkey = keys.iter().flatten().any(|k| k.vk == key.vk && modifiers(k) == all);
            let closes_windows = key.vk == VK_F4 && all & MOD_ALT != 0;
            // One the macro plays itself would stop it
            if !other_hotkey && !closes_windows && !played.contains(&(key.vk, all)) && !more.contains(&(id, all)) {
                more.push((id, all));
            }
        }
    }
    more
}

fn shift_and_ctrl(keys: &[Option<Hotkey>], position: usize) -> Vec<(usize, u32)> {
    let Some(Some(key)) = keys.get(position) else { return vec![] };
    let own = modifiers(key);
    let mut more: Vec<u32> = [MOD_SHIFT, MOD_CONTROL, MOD_SHIFT | MOD_CONTROL].map(|m| m | own).to_vec();
    more.retain(|&all| all != own && !keys.iter().flatten().any(|k| k.vk == key.vk && modifiers(k) == all));
    more.dedup();
    more.into_iter().map(|all| (position, all)).collect()
}

fn with_held(keys: &[Option<Hotkey>], more: &[(usize, u32)]) {
    for id in 0..keys.len() {
        for all in 1..16 {
            unsafe { UnregisterHotKey(null_mut(), (id + MORE * all) as i32) };
        }
    }
    for &(id, all) in more {
        let Some(Some(key)) = keys.get(id) else { continue };
        // One that another program uses is left out
        unsafe { RegisterHotKey(null_mut(), (id + MORE * all as usize) as i32, all | MOD_NOREPEAT, key.vk as u32) };
    }
}

fn register(current: &Mutex<Keys>, keys: Keys) -> Vec<usize> {
    let mut current = current.lock().unwrap();
    with_held(&current, &[]);
    for id in 0..current.len() {
        unsafe { UnregisterHotKey(null_mut(), id as i32) };
    }
    let mut taken = Vec::new();
    for (id, key) in keys.iter().enumerate() {
        let Some(key) = key else { continue };
        if unsafe { RegisterHotKey(null_mut(), id as i32, modifiers(key) | MOD_NOREPEAT, key.vk as u32) } == 0 {
            taken.push(id);
        }
    }
    *current = keys;
    taken
}

/// For example "Ctrl+F6"
pub fn name(key: Hotkey) -> String {
    let mut name = String::new();
    for (on, text) in [(key.ctrl, "Ctrl+"), (key.alt, "Alt+"), (key.shift, "Shift+")] {
        if on {
            name += text;
        }
    }
    name + &key_name(Key { scan: 0, extended: false, vk: key.vk })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Step;
    use std::time::Duration;

    const NONE: Vec<usize> = Vec::new();

    fn plain(vk: u16) -> Hotkey {
        Hotkey { vk, ctrl: false, alt: false, shift: false }
    }

    #[test]
    fn names() {
        assert_eq!(name(plain(VK_F2)), "F2");
        assert_eq!(name(Hotkey { ctrl: true, shift: true, ..plain(b'A' as u16) }), "Ctrl+Shift+A");
        assert_eq!(name(plain(VK_PRIOR)), "Page Up");
        assert_eq!(name(plain(VK_NUMPAD5)), "Num 5");
    }

    fn macro_of(keys: &[(u16, bool)]) -> Macro {
        let step = |&(vk, down): &(u16, bool)| Step { wait: 0, action: Action::Key { key: Key { scan: 0, extended: false, vk }, down } };
        Macro { steps: keys.iter().map(step).collect(), ..Default::default() }
    }

    #[test]
    fn only_modifiers_the_macro_holds_are_added() {
        let (f3, f4) = (Some(plain(VK_F3)), Some(plain(VK_F4)));
        let sprint = macro_of(&[(VK_LSHIFT, true), (b'W' as u16, true), (b'W' as u16, false), (VK_LSHIFT, false)]);
        assert_eq!(more_modifiers(&[None, f3, f4], &[1, 2], &sprint), [(1, MOD_SHIFT), (2, MOD_SHIFT)]);
        assert_eq!(more_modifiers(&[None, f3], &[1], &macro_of(&[(b'W' as u16, true)])), []);
        let one_left = macro_of(&[(VK_LCONTROL, true), (VK_LSHIFT, true), (VK_LCONTROL, false), (VK_LSHIFT, false)]);
        assert_eq!(more_modifiers(&[f3], &[0], &one_left), [(0, MOD_CONTROL), (0, MOD_CONTROL | MOD_SHIFT), (0, MOD_SHIFT)]);
        // Both at once, and Ctrl+F3 keeps its Ctrl
        let both = macro_of(&[(VK_LSHIFT, true), (VK_LWIN, true)]);
        let ctrl = Some(Hotkey { ctrl: true, ..plain(VK_F3) });
        assert_eq!(more_modifiers(&[ctrl], &[0], &both), [(0, MOD_CONTROL | MOD_SHIFT), (0, MOD_CONTROL | MOD_SHIFT | MOD_WIN)]);
        // Alt+F4 closes windows, and Shift+F3 is another hotkey here
        assert_eq!(more_modifiers(&[f4], &[0], &macro_of(&[(VK_LMENU, true)])), []);
        let shift = Some(Hotkey { shift: true, ..plain(VK_F3) });
        assert_eq!(more_modifiers(&[f3, shift], &[0], &sprint), []);
        // A macro that plays Shift+F3 must not stop itself
        assert_eq!(more_modifiers(&[f3], &[0], &macro_of(&[(VK_LSHIFT, true), (VK_F3, true)])), []);
    }

    #[test]
    fn finds_a_hotkey_the_macro_presses() {
        let keys = [None, Some(plain(VK_F3)), Some(Hotkey { shift: true, ..plain(VK_F4) })];
        assert_eq!(played(&keys, &[1, 2], &macro_of(&[(VK_F4, true), (VK_F4, false)])), None);
        assert_eq!(played(&keys, &[1, 2], &macro_of(&[(VK_LSHIFT, true), (VK_F3, true)])), None);
        assert_eq!(played(&keys, &[1, 2], &macro_of(&[(VK_LSHIFT, true), (VK_F4, true)])), Some(2));
        assert_eq!(played(&keys, &[1, 2], &macro_of(&[(VK_F3, true)])), Some(1));
    }

    #[test]
    fn shift_and_ctrl_are_added() {
        let f2 = Some(plain(VK_F2));
        assert_eq!(shift_and_ctrl(&[None, f2], 1), [(1, MOD_SHIFT), (1, MOD_CONTROL), (1, MOD_SHIFT | MOD_CONTROL)]);
        // Shift+F2 is another hotkey here
        let shift = Some(Hotkey { shift: true, ..plain(VK_F2) });
        assert_eq!(shift_and_ctrl(&[f2, shift], 0), [(0, MOD_CONTROL), (0, MOD_SHIFT | MOD_CONTROL)]);
        assert_eq!(shift_and_ctrl(&[shift], 0), [(0, MOD_SHIFT | MOD_CONTROL)]);
        assert_eq!(shift_and_ctrl(&[None], 0), []);
    }

    /// Presses F20 while Shift is held
    #[test]
    #[ignore]
    fn fires_while_shift_is_held() {
        let send_key = |scan, vk, down| assert!(win::send(&[win::input(Action::Key { key: Key { scan, extended: false, vk }, down })]));
        let (send, pressed) = mpsc::channel();
        let keys = Hotkeys::start(move |i| send.send(i).unwrap());
        assert_eq!(keys.set(&[None, Some(plain(VK_F20))]), NONE);
        let press = || {
            send_key(0x2a, VK_LSHIFT, true);
            send_key(0x6b, VK_F20, true);
            send_key(0x6b, VK_F20, false);
            send_key(0x2a, VK_LSHIFT, false);
            pressed.recv_timeout(Duration::from_millis(300)).ok()
        };
        assert_eq!(press(), None);
        keys.with_held(&[1], &macro_of(&[(VK_LSHIFT, true)]));
        assert_eq!(press(), Some(1));
        keys.without_held();
        assert_eq!(press(), None);
    }

    /// Presses F21 and F22
    #[test]
    #[ignore]
    fn fires_reports_taken_and_cleans_up() {
        let tap = |scan, vk| {
            for down in [true, false] {
                assert!(win::send(&[win::input(Action::Key { key: Key { scan, extended: false, vk }, down })]));
            }
        };
        let wait = Duration::from_millis(500);
        let (send, pressed) = mpsc::channel();
        let a = Hotkeys::start(move |i| send.send(i).unwrap());
        assert_eq!(a.set(&[None, Some(plain(VK_F21))]), NONE);
        tap(0x6c, VK_F21);
        assert_eq!(pressed.recv_timeout(wait), Ok(1));

        let b = Hotkeys::start(|_| {});
        assert_eq!(b.set(&[Some(plain(VK_F22)), Some(plain(VK_F21))]), [1]);
        // Replaced, so F21 is free and no longer fires
        assert_eq!(a.set(&[None]), NONE);
        assert_eq!(b.set(&[Some(plain(VK_F21))]), NONE);
        tap(0x6c, VK_F21);
        assert!(pressed.recv_timeout(Duration::from_millis(100)).is_err());
        drop(b);
        assert_eq!(a.set(&[Some(plain(VK_F21)), Some(plain(VK_F22))]), NONE);
        tap(0x6d, VK_F22);
        assert_eq!(pressed.recv_timeout(wait), Ok(1));
    }

    /// Presses F23
    #[test]
    #[ignore]
    fn can_be_set_from_inside_on_press() {
        use std::sync::OnceLock;
        static KEYS: OnceLock<Hotkeys> = OnceLock::new();
        let (send, done) = mpsc::channel();
        let keys = KEYS.get_or_init(|| Hotkeys::start(move |_| send.send(KEYS.get().unwrap().set(&[None])).unwrap()));
        assert_eq!(keys.set(&[Some(plain(VK_F23))]), NONE);
        for down in [true, false] {
            win::send(&[win::input(Action::Key { key: Key { scan: 0x6e, extended: false, vk: VK_F23 }, down })]);
        }
        assert_eq!(done.recv_timeout(Duration::from_secs(1)), Ok(vec![]));
    }
}
