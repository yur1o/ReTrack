//! Shows a still picture of the screen, on which the user picks a color or a part of it.
use crate::{
    look::{Finder, Picture},
    model::Target,
    screenshot::{self, Screenshot},
    target::{self, win},
};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{HiDpi::GetDpiForSystem, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

/// Smallest side of a picture
const SMALL: i32 = 8;
/// The loupe shows this many pixels from top to bottom, this much larger
const LOUPE: (i32, i32) = (17, 8);
// Same colors as our window, as blue, green, red
const INK: u32 = 0xffa0b9;
const CARD: u32 = 0x1b1516;
const TEXT: u32 = 0xf2edee;
const RED: u32 = 0x7c78f0;
/// Most pixels in a picture. Every change saves them again, and a big one takes long to search for.
const LARGE: i32 = 1_000_000;

/// What the user may pick
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Color,
    Picture,
    /// A click is a color and a drag is a picture. For use while recording: the window that is in front stays as it is.
    Either,
}

/// Positions are as recorded: from the inside corner of the target's window, or on the screen without a target
#[derive(Debug)]
pub enum Picked {
    Color { x: i32, y: i32, rgb: [u8; 3] },
    Picture { x: i32, y: i32, picture: Picture },
}

/// Dropping it closes the picker without a result
pub struct Picker {
    over: Arc<AtomicBool>,
    thread_id: u32,
}

impl Picker {
    /// Brings the target's window to the front first. ours is our own window, which is left out.
    /// Gives None if the user cancels.
    pub fn start(
        what: Pick,
        target: Option<Target>,
        ours: isize,
        done: impl FnOnce(io::Result<Option<Picked>>) + Send + 'static,
    ) -> Picker {
        let over = Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        let (ready, is_ready) = mpsc::channel();
        thread::spawn(move || {
            // Creates the message queue, so a cancel cannot get lost
            let mut msg = MSG::default();
            unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
            let _ = ready.send(unsafe { GetCurrentThreadId() });
            let picked = pick(what, target, ours as HWND, &ended);
            if !ended.swap(true, SeqCst) {
                done(picked);
            }
        });
        Picker { over, thread_id: is_ready.recv().expect("picker thread") }
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        if !self.over.swap(true, SeqCst) {
            unsafe { PostThreadMessageW(self.thread_id, WM_APP, 0, 0) };
        }
    }
}

fn pick(what: Pick, target: Option<Target>, ours: HWND, cancelled: &AtomicBool) -> io::Result<Option<Picked>> {
    static CLASS: Once = Once::new();
    let _pixels = win::real_pixels();
    let back = if what == Pick::Either { unsafe { GetForegroundWindow() } } else { ours };
    let mut inside = None;
    if let Some(t) = target {
        if what != Pick::Either {
            target::focus(&t);
            // It has to draw itself, and a restored window slides in
            thread::sleep(Duration::from_millis(300));
        }
        // Looked up now, because a game may minimize itself once the picker is in front
        let Some(place) = win::find(&t).and_then(win::place) else {
            return Err(io::Error::other("Open the macro's window first, so you can pick something in it."));
        };
        inside = Some((t, place));
    }
    let place = win::screen();
    let shot = screenshot::without_ours(place, ours)?;
    if cancelled.load(SeqCst) {
        return Ok(None);
    }
    let class = w!("ReTrack picker");
    unsafe {
        let module = GetModuleHandleW(null());
        CLASS.call_once(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: module,
                hCursor: LoadCursorW(null_mut(), IDC_CROSS),
                lpszClassName: class,
                ..Default::default()
            });
        });
        let cursor = win::cursor();
        let mut view = View::new(what, shot, (cursor.0 - place.x, cursor.1 - place.y));
        view.bounds = inside.as_ref().map(|(_, w)| win::Place { x: w.x - place.x, y: w.y - place.y, ..*w });
        VIEW.set(Some(view));
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, class, WS_POPUP | WS_VISIBLE,
            place.x, place.y, place.width, place.height, null_mut(), null_mut(), module, null(),
        );
        if hwnd.is_null() {
            VIEW.set(None);
            return Err(io::Error::last_os_error());
        }
        // Escape only works in front, and a game may have locked the mouse
        for _ in 0..50 {
            if win::to_front(hwnd) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        ClipCursor(null());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            // The cancel comes without a window
            if msg.hwnd.is_null() && msg.message == WM_APP {
                break;
            }
            DispatchMessageW(&msg);
        }
        SetForegroundWindow(back);
        DestroyWindow(hwnd);
    }
    let Some(mut picked) = VIEW.take().and_then(|v| v.picked) else { return Ok(None) };
    let (Picked::Color { x, y, .. } | Picked::Picture { x, y, .. }) = &mut picked;
    (*x, *y) = (*x + place.x, *y + place.y);
    if let Some((t, w)) = inside {
        let at = target::recorded_at(&t, w, *x, *y);
        // Rounding can end up one past the last pixel
        (*x, *y) = (at.0.min(t.width.max(1) - 1), at.1.min(t.height.max(1) - 1));
    }
    Ok(Some(picked))
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

fn with_view<T>(f: impl FnOnce(&mut View) -> T) -> Option<T> {
    VIEW.with_borrow_mut(|v| v.as_mut().map(f))
}

unsafe extern "system" fn window(hwnd: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    let at = || (long as i16 as i32, (long >> 16) as i16 as i32);
    unsafe {
        match message {
            WM_MOUSEMOVE => {
                with_view(|v| v.at = v.inside(at()));
                InvalidateRect(hwnd, null(), 0);
            }
            WM_LBUTTONDOWN => {
                with_view(|v| {
                    v.at = v.inside(at());
                    v.from = Some(v.at);
                    v.problem = None;
                });
                SetCapture(hwnd);
                InvalidateRect(hwnd, null(), 0);
            }
            // Not on the press, or the program below would get the release
            WM_LBUTTONUP => {
                let done = with_view(|v| {
                    v.at = v.inside(at());
                    v.finish()
                });
                ReleaseCapture();
                InvalidateRect(hwnd, null(), 0);
                if done == Some(true) {
                    PostQuitMessage(0);
                }
            }
            WM_RBUTTONUP | WM_CLOSE => PostQuitMessage(0),
            WM_KEYDOWN if wide as u16 == VK_ESCAPE => PostQuitMessage(0),
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                with_view(|v| {
                    v.draw();
                    BitBlt(dc, 0, 0, v.size.0, v.size.1, v.canvas.dc, 0, 0, SRCCOPY);
                });
                EndPaint(hwnd, &paint);
            }
            _ => return DefWindowProcW(hwnd, message, wide, long),
        }
    }
    0
}

/// A picture in memory that Windows can draw with
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
}

impl Canvas {
    fn new(shot: &Screenshot, darker: bool) -> Canvas {
        let (width, height) = shot.size();
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative means the top row comes first
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let shade = |c: u8| if darker { c / 2 } else { c };
        let pixels: Vec<u8> = shot.pixels().chunks_exact(3).flat_map(|p| [shade(p[2]), shade(p[1]), shade(p[0]), 0]).collect();
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, width as i32, height as i32);
            SetDIBits(screen, bitmap, 0, height as u32, pixels.as_ptr().cast(), &info, DIB_RGB_COLORS);
            ReleaseDC(null_mut(), screen);
            Canvas { dc, bitmap, old: SelectObject(dc, bitmap) }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Everything here is in pixels from the top left of all monitors
struct View {
    what: Pick,
    size: (i32, i32),
    bright: Canvas,
    dark: Canvas,
    canvas: Canvas,
    shot: Screenshot,
    at: (i32, i32),
    /// Where the button went down
    from: Option<(i32, i32)>,
    picked: Option<Picked>,
    /// Inside of the macro's window. While playing nothing else is looked at.
    bounds: Option<win::Place>,
    /// Why the last try did not count
    problem: Option<&'static str>,
}

impl View {
    fn new(what: Pick, shot: Screenshot, at: (i32, i32)) -> View {
        let (width, height) = shot.size();
        let mut view = View {
            what,
            size: (width as i32, height as i32),
            bright: Canvas::new(&shot, false),
            dark: Canvas::new(&shot, true),
            canvas: Canvas::new(&shot, false),
            shot,
            at: (0, 0),
            from: None,
            picked: None,
            bounds: None,
            problem: None,
        };
        view.at = view.inside(at);
        view
    }

    fn inside(&self, (x, y): (i32, i32)) -> (i32, i32) {
        (x.clamp(0, self.size.0 - 1), y.clamp(0, self.size.1 - 1))
    }

    /// Left, top, width, height of what is dragged over
    fn area(&self) -> Option<(i32, i32, i32, i32)> {
        let (from, at) = (self.from?, self.at);
        Some((from.0.min(at.0), from.1.min(at.1), (from.0 - at.0).abs() + 1, (from.1 - at.1).abs() + 1))
    }

    /// True while a picture is being chosen, not a color
    fn picture(&self) -> bool {
        match self.what {
            Pick::Color => false,
            Pick::Picture => true,
            // Nobody holds the mouse perfectly still during a click
            Pick::Either => self.area().is_some_and(|(_, _, w, h)| w.max(h) > 4),
        }
    }

    /// The button was released. True if something is picked.
    fn finish(&mut self) -> bool {
        // Released only, the press was before this window
        let Some((x, y, width, height)) = self.area() else { return false };
        let is_picture = self.picture();
        self.from = None;
        let (x, y, width, height) = if is_picture { (x, y, width, height) } else { (self.at.0, self.at.1, 1, 1) };
        let outside = |b: win::Place| x < b.x || y < b.y || x + width > b.x + b.width || y + height > b.y + b.height;
        if self.bounds.is_some_and(outside) {
            self.problem = Some("Pick inside the macro's window");
        } else if !is_picture {
            self.picked = Some(Picked::Color { x, y, rgb: self.shot.rgb(x as usize, y as usize) });
        } else if width < SMALL || height < SMALL {
            self.problem = Some("Too small, drag a larger box");
        } else if width * height > LARGE {
            self.problem = Some("Too big, drag a smaller box");
        } else {
            let picture = self.shot.crop(x as usize, y as usize, width as usize, height as usize).into();
            if Finder::new(&picture).is_some() {
                self.picked = Some(Picked::Picture { x, y, picture });
            } else {
                self.problem = Some("Almost one color, take in more");
            }
        }
        self.picked.is_some()
    }

    fn draw(&self) {
        let (to, (width, height)) = (self.canvas.dc, self.size);
        let picture = self.picture();
        let base = if picture { &self.dark } else { &self.bright };
        unsafe { BitBlt(to, 0, 0, width, height, base.dc, 0, 0, SRCCOPY) };
        let area = self.area().filter(|_| picture);
        if let Some((x, y, w, h)) = area {
            unsafe { BitBlt(to, x, y, w, h, self.bright.dc, x, y, SRCCOPY) };
            frame(to, x - 1, y - 1, w + 2, h + 2, INK);
        }

        let (pixels, zoom) = LOUPE;
        let side = pixels * zoom;
        let scale = |n: i32| unsafe { n * GetDpiForSystem() as i32 / 96 };
        // An odd number, so one pixel is in the middle
        let across = scale(208) / zoom | 1;
        let (wide, line) = (across * zoom + 2, scale(24));
        let tall = side + 2 * line + scale(16);
        // Next to the mouse, away from what is dragged over, on a side with room
        let (left, top, right, bottom) = self.monitor();
        let from = self.from.unwrap_or(self.at);
        let beside = |at: i32, from: i32, size: i32, low: i32, high: i32| {
            let (before, after) = (at - 24 - size, at + 24);
            if after + size > high || from > at && before >= low { before.max(low) } else { after }
        };
        let (x, y) = (beside(self.at.0, from.0, wide, left, right), beside(self.at.1, from.1, tall, top, bottom));
        fill(to, x, y, wide, tall, CARD);
        let (lx, ly) = (x + 1, y + 1);
        unsafe {
            SetStretchBltMode(to, COLORONCOLOR);
            StretchBlt(to, lx, ly, wide - 2, side, self.bright.dc, self.at.0 - across / 2, self.at.1 - pixels / 2, across, pixels, SRCCOPY);
        }
        // The pixel under the mouse, with a dark line around the light one so it shows on every color
        let (mx, my) = (lx + across / 2 * zoom, ly + pixels / 2 * zoom);
        frame(to, mx - 2, my - 2, zoom + 4, zoom + 4, CARD);
        frame(to, mx - 1, my - 1, zoom + 2, zoom + 2, TEXT);

        let [r, g, b] = self.shot.rgb(self.at.0 as usize, self.at.1 as usize);
        let first = match (picture, area) {
            (false, _) => format!("#{r:02X}{g:02X}{b:02X}"),
            (true, Some((_, _, w, h))) => format!("{w} x {h}"),
            (true, None) => "Drag over the picture".into(),
        };
        let (second, color) = match (self.problem, self.what) {
            (Some(problem), _) => (problem, RED),
            (None, Pick::Color) => ("Click to pick, Escape cancels", TEXT),
            (None, Pick::Either) if !picture => ("Click a color or drag a picture", TEXT),
            _ => ("Escape cancels", TEXT),
        };
        let text_top = y + side + scale(8);
        let mut text_left = x + scale(12);
        if !picture {
            let size = scale(14);
            let swatch = (text_left, text_top + (line - size) / 2);
            fill(to, swatch.0, swatch.1, size, size, r as u32 | (g as u32) << 8 | (b as u32) << 16);
            frame(to, swatch.0, swatch.1, size, size, TEXT);
            text_left += size + scale(8);
        }
        unsafe {
            let font = CreateFontW(
                -scale(13), 0, 0, 0, FW_MEDIUM as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, w!("Segoe UI"),
            );
            let old = SelectObject(to, font);
            SetBkMode(to, TRANSPARENT as i32);
            for (text, left, top, color) in [(first.as_str(), text_left, text_top, TEXT), (second, x + scale(12), text_top + line, color)] {
                SetTextColor(to, color);
                let text: Vec<u16> = text.encode_utf16().collect();
                let mut place = RECT { left, top, right: x + wide, bottom: top + line };
                DrawTextW(to, text.as_ptr(), text.len() as i32, &mut place, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            }
            SelectObject(to, old);
            DeleteObject(font);
        }
        frame(to, x, y, wide, tall, INK);
    }

    /// Edges of the monitor the mouse is on
    fn monitor(&self) -> (i32, i32, i32, i32) {
        let screen = win::screen();
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let point = POINT { x: self.at.0 + screen.x, y: self.at.1 + screen.y };
        unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) };
        let r = info.rcMonitor;
        (r.left - screen.x, r.top - screen.y, r.right - screen.x, r.bottom - screen.y)
    }
}

fn fill(dc: HDC, x: i32, y: i32, width: i32, height: i32, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &RECT { left: x, top: y, right: x + width, bottom: y + height }, brush);
        DeleteObject(brush);
    }
}

/// One pixel wide
fn frame(dc: HDC, x: i32, y: i32, width: i32, height: i32, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FrameRect(dc, &RECT { left: x, top: y, right: x + width, bottom: y + height }, brush);
        DeleteObject(brush);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Covers the screen for a few seconds and moves the mouse
    #[test]
    #[ignore]
    fn picks_with_the_real_mouse() {
        use crate::{model::{Action, Button}, target::win::testing::send_foreign};
        let _pixels = win::real_pixels();
        let (front, home) = (unsafe { GetForegroundWindow() }, win::cursor());
        let mut window = win::testing::TestWindow::open(false);
        thread::sleep(Duration::from_millis(400));
        let target = win::describe(window.hwnd as HWND);
        let p = win::place(window.hwnd as HWND).unwrap();
        let seen = screenshot::copy(p).unwrap();
        let open = |what| {
            let (send, got) = mpsc::channel();
            let picker = Picker::start(what, target.clone(), 0, move |p| send.send(p).unwrap());
            let up = || unsafe { FindWindowW(w!("ReTrack picker"), null()) };
            for _ in 0..300 {
                if !up().is_null() && unsafe { GetForegroundWindow() } == up() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(unsafe { GetForegroundWindow() }, up(), "the picker is not in front");
            (picker, got)
        };
        let to = |x: i32, y: i32| {
            send_foreign(Action::Move { x: p.x + x, y: p.y + y });
            thread::sleep(Duration::from_millis(60));
        };
        let press = |down| {
            send_foreign(Action::Button { button: Button::Left, down });
            thread::sleep(Duration::from_millis(60));
        };
        let wait = |got: mpsc::Receiver<io::Result<Option<Picked>>>| got.recv_timeout(Duration::from_secs(3)).unwrap();

        let (_picker, got) = open(Pick::Color);
        to(30, 20);
        (press(true), press(false));
        let Ok(Some(Picked::Color { x, y, rgb })) = wait(got) else { panic!("no color") };
        assert_eq!((x, y, rgb), (30, 20, seen.rgb(30, 20)));

        // The window's own text is in its corner
        let (_picker, got) = open(Pick::Either);
        to(90, 22);
        press(true);
        to(1, 1);
        press(false);
        let Ok(Some(Picked::Picture { x, y, picture })) = wait(got) else { panic!("no picture") };
        assert_eq!((x, y, picture), (1, 1, seen.crop(1, 1, 90, 22).into()));

        // A click outside the macro's window does not count, so it stays open
        let (_picker, got) = open(Pick::Either);
        to(p.width + 60, 20);
        (press(true), press(false));
        assert!(got.recv_timeout(Duration::from_millis(300)).is_err());
        let escape = |down| send_foreign(Action::Key { key: crate::model::Key { scan: 1, extended: false, vk: VK_ESCAPE }, down });
        (escape(true), escape(false));
        assert!(matches!(wait(got), Ok(None)));

        let (picker, got) = open(Pick::Picture);
        drop(picker);
        assert!(got.recv_timeout(Duration::from_secs(1)).is_err(), "cancelled, so nothing comes back");
        assert!(unsafe { FindWindowW(w!("ReTrack picker"), null()) }.is_null());
        window.close();
        send_foreign(Action::Move { x: home.0, y: home.1 });
        win::to_front(front);
    }

    /// Draws in memory only, no window opens. Set RETRACK_SHOTS to a folder to keep the pictures.
    #[test]
    fn picks_what_is_under_the_mouse() {
        // With a pattern in it, or it would count as almost one color
        let blue = |x: usize, y: usize| if (x / 10 + y / 10) % 2 == 0 && x < 500 { 90 } else { 220 };
        let pixels = (0..400 * 640).flat_map(|i| [(i % 640 / 3) as u8, (i / 640 / 2) as u8, blue(i % 640, i / 640)]).collect();
        let shot = Screenshot::new(640, 400, pixels);
        let keep = |v: &View, name: &str| {
            v.draw();
            let Ok(folder) = std::env::var("RETRACK_SHOTS") else { return };
            let pixels = (0..400).flat_map(|y| (0..640).map(move |x| (x, y))).flat_map(|(x, y)| {
                let c = unsafe { GetPixel(v.canvas.dc, x, y) };
                [c as u8, (c >> 8) as u8, (c >> 16) as u8]
            });
            std::fs::write(format!("{folder}/{name}.png"), Screenshot::new(640, 400, pixels.collect()).encode().unwrap()).unwrap();
        };

        let mut v = View::new(Pick::Color, shot.clone(), (-50, 9000));
        assert_eq!(v.at, (0, 399));
        assert!(!v.finish(), "a release without a press");
        v.at = (300, 100);
        keep(&v, "picker-color");
        v.from = Some((299, 100));
        assert!(v.finish());
        assert!(matches!(v.picked, Some(Picked::Color { x: 300, y: 100, rgb: [100, 50, 90] })));

        let mut v = View::new(Pick::Picture, shot.clone(), (10, 10));
        v.from = Some((10, 10));
        v.at = (16, 40);
        assert!(!v.finish() && v.from.is_none(), "too small, so try again");
        v.from = Some((200, 150));
        v.at = (101, 91);
        v.draw();
        v.from = Some((101, 91));
        v.at = (200, 150);
        keep(&v, "picker-picture");
        assert!(v.finish());
        let Some(Picked::Picture { x, y, picture }) = v.picked.take() else { panic!() };
        assert_eq!((x, y, picture), (101, 91, shot.crop(101, 91, 100, 60).into()));

        // Both in one: a click that slips a little is still a color
        let mut v = View::new(Pick::Either, shot.clone(), (300, 100));
        v.bounds = Some(win::Place { x: 50, y: 50, width: 550, height: 300 });
        keep(&v, "picker-either");
        v.from = Some((298, 101));
        assert!(!v.picture() && v.finish());
        assert!(matches!(v.picked.take(), Some(Picked::Color { x: 300, y: 100, .. })));
        for (from, at, picked) in [((200, 150), (260, 190), true), ((520, 150), (590, 190), false), ((40, 60), (100, 100), false), ((49, 60), (49, 60), false)] {
            (v.from, v.at) = (Some(from), at);
            assert_eq!(v.finish(), picked, "{from:?} to {at:?}");
            assert!(picked == v.problem.is_none() && picked == matches!(v.picked.take(), Some(Picked::Picture { .. })));
            keep(&v, "picker-problem");
        }
    }
}
