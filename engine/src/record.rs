use crate::{
    edit::GIVE_UP,
    look::Picture,
    model::{Action, Button, Hotkey, Key, Look, Macro, OUR_INPUT, Step, Target, Watch},
    pick::Picked,
    target::{scaled, win},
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
    /// The ones that also work while Shift or Ctrl is held
    pub with_shift: Vec<Hotkey>,
}

enum Order {
    Pause,
    /// With what the macro has to wait for here
    Resume(Option<Picked>),
}
const ORDER: u32 = WM_APP + 1;

/// Far outside any screen, and a file can still hold it
const MAX_PLACE: i32 = 100_000;

pub const NOTHING: usize = 0;
/// A click on it now becomes a click on the picture
pub const CLICK_IT: usize = 1;
/// That click was seen
pub const CLICKED: usize = 2;

pub struct Recorder {
    count: Arc<AtomicUsize>,
    hint: Arc<AtomicUsize>,
    target: Option<Target>,
    orders: mpsc::Sender<Order>,
    thread_id: u32,
    thread: Option<JoinHandle<Macro>>,
}

impl Recorder {
    pub fn start(options: RecordOptions) -> io::Result<Recorder> {
        let count = Arc::new(AtomicUsize::new(0));
        let (ready, is_ready) = mpsc::channel();
        let (orders, to_do) = mpsc::channel();
        let counter = count.clone();
        let hint = Arc::new(AtomicUsize::new(NOTHING));
        let hints = hint.clone();
        let thread = thread::spawn(move || {
            record(options, (counter, hints), &ready, to_do).unwrap_or_else(|error| {
                let _ = ready.send(Err(error));
                Macro::default()
            })
        });
        let (thread_id, target) = is_ready.recv().map_err(io::Error::other)??;
        Ok(Recorder { count, hint, target, orders, thread_id, thread: Some(thread) })
    }
    /// The window it follows
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }
    /// What the user should know about the picture that was just picked: NOTHING, CLICK_IT or CLICKED
    pub fn hint(&self) -> usize {
        self.hint.load(Relaxed)
    }
    /// Leaves everything out until resume
    pub fn pause(&self) {
        self.order(Order::Pause);
    }
    /// Goes on, as if no time has passed
    pub fn resume(&self, picked: Option<Picked>) {
        self.order(Order::Resume(picked));
    }
    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
        unsafe { PostThreadMessageW(self.thread_id, ORDER, 0, 0) };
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
        if let Some((start, log)) = log
            && log.paused.is_none()
        {
            let t = start.elapsed().as_micros() as u64;
            f(log, t);
            if let Some(back) = log.rewind.take() {
                *start += Duration::from_micros(t.saturating_sub(back));
            }
        }
    });
}

fn carry_out(order: Order) {
    LOG.with_borrow_mut(|log| {
        let Some((start, log)) = log else { return };
        match order {
            Order::Pause => log.paused = Some(start.elapsed().as_micros() as u64),
            Order::Resume(picked) => {
                if let Some(t) = log.paused.take() {
                    let t = log.resume(t, picked, win::keys_down());
                    *start = Instant::now() - Duration::from_micros(t);
                }
            }
        }
    });
}

type Ready = mpsc::Sender<io::Result<(u32, Option<Target>)>>;

fn record(options: RecordOptions, (count, hint): (Arc<AtomicUsize>, Arc<AtomicUsize>), ready: &Ready, orders: mpsc::Receiver<Order>) -> io::Result<Macro> {
    let _pixels = win::real_pixels();
    win::top_priority();
    let window = if options.follow_window { win::front_window() } else { None };
    let target = window.and_then(win::describe);
    let window = window.filter(|_| target.is_some());

    let mut log = Log::new(options.ignore, count);
    log.with_shift = options.with_shift;
    log.hint = hint;
    log.set_origin(window.and_then(win::place));
    LOG.set(Some((Instant::now(), log)));
    let _raw = RawMouse::listen()?;
    let _mouse = win::hook(WH_MOUSE_LL, Some(mouse_hook))?;
    let _keys = win::hook(WH_KEYBOARD_LL, Some(key_hook))?;
    // Input waits for our hooks from here on, so nothing changes between this and the first message
    with_log(|log, _| log.already_down(win::keys_down()));
    unsafe { SetTimer(null_mut(), 0, 100, None) };
    let _ = ready.send(Ok((unsafe { GetCurrentThreadId() }, target.clone())));

    let mut checked = Instant::now();
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        match msg.message {
            WM_INPUT => raw_mouse(msg.lParam),
            ORDER => orders.try_iter().for_each(carry_out),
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
    let (start, mut log) = LOG.take().expect("set above");
    let end = log.paused.unwrap_or_else(|| start.elapsed().as_micros() as u64);
    let pictures = std::mem::take(&mut log.pictures);
    let mut steps = log.finish(end);
    keep_end(&mut steps, end);
    Ok(Macro { steps, target, pictures })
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
            let ours = down && win::is_ours(win::window_at(at.0, at.1));
            with_log(|log, t| if !log.leaves_out(ours) { log.button(t, at, button, down) });
            if !down {
                // The window may have been dragged, look where it is now
                unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
            }
        };
        let wheel = |sideways| {
            let ours = win::is_ours(win::window_at(at.0, at.1));
            with_log(|log, t| if !log.leaves_out(ours) { log.wheel(t, at, high as i16 as i32, sideways) });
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
            WM_MOUSEWHEEL => wheel(false),
            WM_MOUSEHWHEEL => wheel(true),
            _ => {}
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn key_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let k = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if code >= 0 && k.dwExtraInfo != OUR_INPUT {
        let down = k.flags & LLKHF_UP == 0;
        let ours = down && win::is_ours(unsafe { GetForegroundWindow() });
        with_log(|log, t| if !log.leaves_out(ours) { log.key(t, win::hooked_key(k), down) });
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

/// The wait before the stop hotkey matters when the macro repeats, so a mouse move that goes nowhere holds it
fn keep_end(steps: &mut Vec<Step>, end: u64) {
    let wait = end.saturating_sub(steps.iter().map(|s| s.wait).sum());
    if steps.is_empty() || wait == 0 {
        return;
    }
    let last = steps.iter().rev().map(|s| s.action).find(|a| matches!(a, Action::Move { .. } | Action::MoveBy { .. } | Action::Watch(_)));
    let action = last.filter(|a| matches!(a, Action::Move { .. })).unwrap_or(Action::MoveBy { dx: 0, dy: 0 });
    steps.push(Step { wait, action });
}

/// A key that is down, and the step that pressed it unless it is left out
struct Held {
    key: Key,
    step: Option<usize>,
}

struct Fresh {
    /// Step that waits for it
    step: usize,
    picture: usize,
    /// Left, top, right, bottom
    area: [i32; 4],
}

impl Fresh {
    /// At is a recorded position
    fn holds(&self, (x, y): (i32, i32)) -> bool {
        (self.area[0]..self.area[2]).contains(&x) && (self.area[1]..self.area[3]).contains(&y)
    }
}

/// Turns what the hooks see into steps. No Windows calls, so it can be tested on plain data.
struct Log {
    ignore: Vec<Hotkey>,
    with_shift: Vec<Hotkey>,
    /// When the pause began
    paused: Option<u64>,
    pictures: Vec<Arc<Picture>>,
    /// The picture that was just picked. A click on it now means the macro must click it.
    fresh: Option<Fresh>,
    hint: Arc<AtomicUsize>,
    /// The click on it that is going on, with the step of its press
    clicking: Option<(Fresh, usize)>,
    /// Set the clock back to this
    rewind: Option<u64>,
    /// Microseconds since the start. None was removed again.
    steps: Vec<(u64, Option<Action>)>,
    count: Arc<AtomicUsize>,
    /// Where the followed window is now
    place: win::Place,
    /// The size it had at the start, which positions are saved for. 0 without a window.
    size: (i32, i32),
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
            with_shift: vec![],
            paused: None,
            pictures: vec![],
            fresh: None,
            hint: Arc::default(),
            clicking: None,
            rewind: None,
            // shortcut: growing past this copies the list inside a hook (10 ms or so), use chunks if anyone notices
            steps: Vec::with_capacity(1 << 20),
            count,
            place: win::Place { x: 0, y: 0, width: 0, height: 0 },
            size: (0, 0),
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
        if matches!(action, Action::Key { down: true, .. } | Action::Button { down: true, .. } | Action::Wheel { .. }) {
            self.fresh = None;
            self.hint.store(NOTHING, Relaxed);
        }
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
            && self.place != place
        {
            if self.size == (0, 0) {
                self.size = (place.width, place.height);
            }
            self.place = place;
            self.cursor = None;
        }
    }

    /// Screen position to a position as it is saved
    fn saved(&self, at: (i32, i32)) -> (i32, i32) {
        let (x, y) = scaled(self.size, self.place, at.0, at.1);
        // A window can get so small that a file could not hold the number
        (x.clamp(-MAX_PLACE, MAX_PLACE), y.clamp(-MAX_PLACE, MAX_PLACE))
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
        let windows = self.keys.iter().any(|h| matches!(h.key.vk, VK_LWIN | VK_RWIN));
        let pressed = win::with_modifiers(key.vk, self.keys.iter().map(|h| h.key.vk));
        let mut is_hotkey = !windows && self.ignore.contains(&pressed);
        if is_hotkey {
            self.drop_modifiers();
        } else {
            // Shift and Ctrl are held for the game then, so they stay
            let more = |k: &Hotkey| pressed == Hotkey { shift: pressed.shift | k.shift, ctrl: pressed.ctrl | k.ctrl, ..*k };
            is_hotkey = !windows && self.with_shift.iter().any(more);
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
            let (x, y) = self.saved(at);
            self.push(t, Action::Move { x, y });
        }
    }

    fn button(&mut self, t: u64, at: (i32, i32), button: Button, down: bool) {
        // Skips the release of a button that was pressed before the start
        if down == self.buttons.contains(&button) {
            return;
        }
        if button == Button::Left && !down && self.clicked_picture(at) {
            return;
        }
        let saved = self.saved(at);
        let fresh = self.fresh.take_if(|f| button == Button::Left && down && f.holds(saved));
        self.moved(t, at);
        let step = self.push(t, Action::Button { button, down });
        if down {
            self.buttons.push(button);
            if button == Button::Left {
                self.clicking = fresh.map(|f| (f, step));
            }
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

    /// The left button was released. True if that was a click on the picture that was just picked.
    /// The macro then clicks the picture, so the click on this place goes out again.
    fn clicked_picture(&mut self, at: (i32, i32)) -> bool {
        let Some((f, press)) = self.clicking.take() else { return false };
        if !f.holds(self.saved(at)) {
            return false;
        }
        Arc::make_mut(&mut self.pictures[f.picture]).click = true;
        self.buttons.retain(|b| *b != Button::Left);
        self.take(press);
        // The way there is not needed either
        for i in f.step + 1..self.steps.len() {
            if matches!(self.steps[i].1, Some(Action::Move { .. })) {
                self.take(i);
            }
        }
        self.cursor = None;
        self.hint.store(CLICKED, Relaxed);
        self.rewind = self.steps.iter().rev().find(|s| s.1.is_some()).map(|s| s.0);
        true
    }

    /// What the user does in our own window is not for the macro, such as moving it or the click on Stop.
    /// While a game holds the mouse it gets the click, even if our window is there.
    fn leaves_out(&self, ours: bool) -> bool {
        ours && !self.captured && self.buttons.is_empty()
    }

    /// Goes on after a pause that began at t. Gives the time it is now for the recording.
    fn resume(&mut self, mut t: u64, picked: Option<Picked>, down: Vec<u16>) -> u64 {
        let (mut fresh, any) = (None, picked.is_some());
        if let Some(picked) = picked {
            t = self.close_gap(t);
            let look = match picked {
                Picked::Color { x, y, rgb } => Look::Color { x, y, rgb },
                Picked::Picture { x, y, picture } => {
                    let (width, height) = picture.shot.size();
                    let (width, height) = self.saved((self.place.x + width as i32, self.place.y + height as i32));
                    fresh = Some(Fresh { step: self.steps.len(), picture: self.pictures.len(), area: [x, y, x + width, y + height] });
                    self.pictures.push(picture.into());
                    Look::Picture(self.pictures.len() - 1)
                }
            };
            self.push(t, Action::Watch(Watch { look, limit: GIVE_UP, go_on: false }));
        }
        // What was let go meanwhile. After the wait, so a macro can hold a key until it sees something.
        let (still, gone): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.keys).into_iter().partition(|h| down.contains(&h.key.vk));
        for held in gone.iter().filter(|h| h.step.is_some()) {
            self.push(t, Action::Key { key: held.key, down: false });
        }
        self.already_down(down.into_iter().filter(|vk| !still.iter().any(|h| h.key.vk == *vk)).collect());
        self.keys.extend(still);
        for button in std::mem::take(&mut self.buttons) {
            self.push(t, Action::Button { button, down: false });
        }
        (self.cursor, self.captured, self.raw_right, self.right_release) = (None, false, false, None);
        self.clicking = None;
        // If it was cancelled, an earlier picture can still be clicked
        if any {
            self.hint.store(if fresh.is_some() { CLICK_IT } else { NOTHING }, Relaxed);
            self.fresh = fresh;
        }
        t
    }

    /// The user waited for something to appear, and from now on the macro does that itself.
    /// So this keeps at most a second since the last thing that was done, and only the last mouse position.
    fn close_gap(&mut self, t: u64) -> u64 {
        let last = self.steps.iter().rposition(|(_, a)| a.is_some_and(|a| !matches!(a, Action::Move { .. })));
        let t = t.min(last.map_or(0, |i| self.steps[i].0) + 1_000_000);
        let moves: Vec<usize> = (last.map_or(0, |i| i + 1)..self.steps.len()).filter(|&i| self.steps[i].1.is_some()).collect();
        if let Some((&end, path)) = moves.split_last() {
            for &i in path {
                self.take(i);
            }
            self.steps[end].0 = self.steps[end].0.min(t);
        }
        t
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
    use crate::{screenshot::Screenshot, target::win::testing::*};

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
        let start = || Recorder::start(RecordOptions { follow_window: false, ignore: vec![], with_shift: vec![] }).unwrap();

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
        let r = Recorder::start(RecordOptions { follow_window: true, ignore: vec![], with_shift: vec![] }).unwrap();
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
    fn stops_while_sprinting_and_keeps_the_shift() {
        let mut l = log(&[hotkey(F6, false, false)]);
        l.with_shift = vec![hotkey(F6, false, false)];
        l.key(10, k(65), true);
        l.key(20, k(VK_LSHIFT), true);
        l.key(90, k(F6), true);
        let (all, end) = (done(l, 100), [press(65), press(VK_LSHIFT)]);
        assert_eq!(all[..2], [(10, end[0]), (20, end[1])]);
        assert_eq!(all.len(), 4, "only the two releases follow: {all:?}");
    }

    #[test]
    fn a_wait_replaces_the_time_the_user_waited() {
        let color = || Some(Picked::Color { x: 5, y: 6, rgb: [1, 2, 3] });
        let watch = Action::Watch(Watch { look: Look::Color { x: 5, y: 6, rgb: [1, 2, 3] }, limit: GIVE_UP, go_on: false });
        let second = 1_000_000;
        let mut l = log(&[]);
        l.key(100, k(65), true);
        l.key(200, k(65), false);
        l.moved(300, (1, 1));
        l.moved(9 * second, (8, 8));
        let t = l.resume(10 * second, color(), vec![]);
        assert_eq!(t, second + 200);
        l.moved(t + 50, (8, 8));
        let to = Action::Move { x: 8, y: 8 };
        assert_eq!(done(l, t + 60), [(100, press(65)), (200, lift(65)), (t, to), (t, watch), (t + 50, to)]);

        // W is held until it is seen, S still is afterwards, and the mouse button is let go
        let (w, s) = (b'W' as u16, b'S' as u16);
        let mut l = log(&[]);
        l.key(10, k(w), true);
        l.key(20, k(s), true);
        l.button(30, (1, 1), Button::Right, true);
        assert_eq!(l.resume(500, color(), vec![s, 7]), 500);
        l.key(600, k(s), false);
        l.key(610, k(7), false);
        l.button(620, (1, 1), Button::Right, false);
        let right = |down| Action::Button { button: Button::Right, down };
        let want = [(10, press(w)), (20, press(s)), (30, Action::Move { x: 1, y: 1 }), (30, right(true)), (500, watch), (500, lift(w)), (500, right(false)), (600, lift(s))];
        assert_eq!(done(l, 700), want);

        // Cancelled: nothing is left out
        let mut l = log(&[]);
        l.moved(300, (1, 1));
        l.moved(400, (2, 2));
        assert_eq!(l.resume(9 * second, None, vec![]), 9 * second);
        assert_eq!(done(l, 9 * second).len(), 2);
    }

    #[test]
    fn a_click_on_the_new_picture_becomes_a_click_on_the_picture() {
        let picture = || Picture::from(Screenshot::new(20, 10, vec![9; 600]));
        let start = |l: &mut Log| {
            l.set_origin(Some(win::Place { x: 1000, y: 500, width: 300, height: 300 }));
            l.key(10, k(49), true);
            l.key(20, k(49), false);
            assert_eq!(l.resume(900, Some(Picked::Picture { x: 100, y: 50, picture: picture() }), vec![]), 900);
            l.moved(1000, (1050, 520));
        };
        let watch = Action::Watch(Watch { look: Look::Picture(0), limit: GIVE_UP, go_on: false });
        let mut l = log(&[]);
        start(&mut l);
        l.button(2000, (1110, 555), Button::Left, true);
        l.moved(2050, (1111, 555));
        l.button(2100, (1111, 555), Button::Left, false);
        assert_eq!(l.rewind, Some(900));
        assert!(l.pictures[0].click && l.hint.load(Relaxed) == CLICKED);
        // Only the first click counts, a second one is a normal click
        l.button(950, (1110, 555), Button::Left, true);
        l.button(960, (1110, 555), Button::Left, false);
        let left = |down| Action::Button { button: Button::Left, down };
        assert_eq!(done(l, 970), [(10, press(49)), (20, lift(49)), (900, watch), (950, Action::Move { x: 110, y: 55 }), (950, left(true)), (960, left(false))]);

        // A press on our own window does not count, and cancelling a second pick keeps the first one
        let mut l = log(&[]);
        start(&mut l);
        assert!(l.leaves_out(true) && !l.leaves_out(false));
        l.button(1600, (1110, 555), Button::Left, false);
        assert_eq!(l.resume(1700, None, vec![]), 1700);
        assert_eq!((l.pictures[0].click, l.hint.load(Relaxed)), (false, CLICK_IT));
        // Dragged away from it, so it was no click
        l.button(2000, (1110, 555), Button::Left, true);
        l.button(2100, (1190, 555), Button::Left, false);
        assert!(!l.pictures[0].click && l.rewind.is_none());
        assert_eq!(done(l, 2200).iter().filter(|s| matches!(s.1, Action::Button { .. })).count(), 2);

        // Next to it, or after another key, it stays a click on that place
        for key_first in [false, true] {
            let mut l = log(&[]);
            start(&mut l);
            if key_first {
                l.key(1500, k(65), true);
            }
            let x = if key_first { 1110 } else { 1120 };
            l.button(2000, (x, 555), Button::Left, true);
            l.button(2100, (x, 555), Button::Left, false);
            assert!(!l.pictures[0].click && l.rewind.is_none() && l.hint.load(Relaxed) == NOTHING);
            assert!(done(l, 2200).iter().any(|s| s.1 == left(true)));
        }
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
    fn positions_are_saved_for_the_size_at_the_start() {
        let place = |width, height| Some(win::Place { x: 100, y: 0, width, height });
        let mut l = log(&[]);
        l.set_origin(place(800, 600));
        l.moved(1, (500, 300));
        l.set_origin(place(1600, 1200));
        l.moved(2, (900, 600));
        // A picture of 100 by 100 on the larger window
        let shot = Screenshot::new(100, 100, vec![7; 30_000]);
        l.resume(3, Some(Picked::Picture { x: 200, y: 200, picture: shot.into() }), vec![]);
        l.button(4, (100 + 498, 498), Button::Left, true);
        l.button(5, (100 + 498, 498), Button::Left, false);
        assert_eq!(l.hint.load(Relaxed), CLICKED);
        l.moved(6, (100 + 502, 502));
        let moves: Vec<_> = done(l, 9).into_iter().filter(|s| matches!(s.1, Action::Move { .. })).map(|s| s.1).collect();
        // The first is left out, as only the last one before a wait counts
        assert_eq!(moves, [Action::Move { x: 400, y: 300 }, Action::Move { x: 251, y: 251 }]);
    }

    #[test]
    fn a_nearly_closed_window_can_still_be_saved() {
        let mut l = log(&[]);
        l.set_origin(Some(win::Place { x: 0, y: 0, width: 1920, height: 1080 }));
        l.set_origin(Some(win::Place { x: 0, y: 0, width: 200, height: 1 }));
        l.moved(2, (300, 1000));
        assert_eq!(done(l, 9), [(2, Action::Move { x: 2880, y: MAX_PLACE })]);
    }

    #[test]
    fn a_game_that_holds_the_mouse_gets_the_click_over_our_window() {
        let mut l = log(&[]);
        assert!(l.leaves_out(true));
        l.button(1, (5, 5), Button::Right, true);
        assert!(!l.leaves_out(true));
        l.button(2, (5, 5), Button::Right, false);
        l.captured = true;
        assert!(!l.leaves_out(true));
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
