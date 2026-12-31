//! Shows the window with made up data.
//! demo <state> [--shot file.png], "demo tour" to go through the window sizes, or "demo check" to click through the window without showing it.
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent, software_renderer::*};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, ModelTracker, PlatformError, SharedPixelBuffer, SharedString, VecModel};
use std::{cell::Cell, cell::RefCell, rc::Rc, time::Duration};
use ui::*;

const STATES: &str = "idle empty recording playing paused clicking editor editor-big settings strip strip-recording strip-paused strip-error editor-adding editor-empty editor-wait picture picture-problem picture-recording strip-hint strip-got compact compact-recording compact-playing compact-paused compact-clicking compact-empty compact-error unopened error long tour";

fn list<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn fill(app: &App, state: &str) {
    let api = app.global::<Api>();
    let long = state == "long";
    let empty = state.ends_with("empty") && state != "editor-empty";
    api.set_version("0.2.0".into());
    let keys = if long { ["Ctrl+F2", "Ctrl+F3", "Pause", "CapsLock", "F6"] } else { ["F2", "F3", "F4", "F8", "F6"] };
    let labels = ["Record", "Play or stop", "Pause", "Auto clicker", "Add a wait while recording"];
    api.set_hotkeys(list((0..5).map(|i| HotkeyRow {
        label: labels[i].into(), key: keys[i].into(),
        listening: state == "settings" && i == 1, taken: state == "settings" && i == 3,
    }).collect()));
    let mut macros = vec![
        ("Weekly timesheet", "2:10, 2,665 steps"), ("Fishing", "48.2 s, 312 steps"),
        ("Rename photos", "12.0 s, 41 steps"), ("Daily rewards", "1:02:10, 118,204 steps"),
        ("Export invoices", "8.4 s, 27 steps"), ("Lava farm route", "31.7 s, 96 steps"), ("Refresh page", "5.1 s, 9 steps"),
    ];
    if long {
        macros[0] = ("Weekly timesheet for every project, with the notes, the totals and the export at the end", "12:34:56, 1,234,567 steps");
        macros[2].0 = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
    }
    if empty { macros.clear(); }
    if let Some((name, detail)) = macros.first() {
        api.set_has_macro(true);
        api.set_macro_name((*name).into());
        api.set_macro_detail(detail.replace(", ", "  ·  ").into());
        api.set_target_name(if long { "Timesheet, a window with a very long title" } else { "Timesheet" }.into());
        api.set_selected(0);
    }
    api.set_macros(list(macros.iter().map(|(n, d)| {
        let (length, steps) = d.split_once(", ").unwrap();
        MacroItem { name: (*n).into(), length: length.into(), steps: steps.into() }
    }).collect()));
    (api.set_repeat(1), api.set_repeat_times(if long { 100_000 } else { 10 }), api.set_repeat_minutes(30));
    (api.set_speed(if long { 1.25 } else { 1.0 }), api.set_follow_window(true));
    (api.set_click_ms(if long { 3_600_000 } else { 100 }), api.set_click_x(-1920), api.set_click_y(1080));
    (api.set_strip_while_running(true), api.set_on_top(state == "settings"));

    let run = |mode, time: &str, count: &str, progress| {
        api.set_mode(mode);
        api.set_time(time.into());
        api.set_count(count.into());
        api.set_progress(progress);
    };
    match state.trim_start_matches("strip-").trim_start_matches("compact-") {
        "recording" => run(Mode::Recording, "00:00:12", "214 steps  ·  F6 adds a wait", 0.0),
        "playing" | "strip" => run(Mode::Playing, "00:04:37", "Loop 3 of 10", 0.27),
        "paused" => run(Mode::Paused, "00:04:37", "Loop 3 of 10", 0.27),
        "clicking" => run(Mode::Clicking, "00:02:00", "1,204 clicks", 0.0),
        "hint" | "got" => {
            run(Mode::Recording, "00:00:12", "2 steps", 0.0);
            api.set_notice(if state == "strip-hint" { "Now click the picture to continue" } else { "Got it, the macro will click this picture" }.into());
        }
        "error" => {
            api.set_notice("The macro stopped because the Timesheet window was closed. Open it and press Play to start again.".into());
            api.set_notice_is_error(true);
        }
        "unopened" => {
            (api.set_has_macro(false), api.set_selected(-1), api.set_repeat(3));
            api.set_notice("Import a file or press Record.".into());
        }
        "long" => api.set_click_fixed(true),
        "settings" => {
            api.set_view(View::Settings);
            api.set_webhook("https://discord.com/api/webhooks/1234567890/abcdefghijklmnopqrstuvwxyz".into());
            api.set_webhook_state("Sent".into());
            api.set_webhook_when(2);
            api.set_webhook_minutes(30);
        }
        _ => {}
    }
    api.set_strip(state.starts_with("strip"));
    api.set_compact(state.starts_with("compact"));
    if state.starts_with("picture") {
        // A white arrow on a dark ground, with the ground removed
        let pixels: Vec<u8> = (0..70 * 70).flat_map(|i| {
            let (x, y) = (i % 70, i / 70i32);
            let far = (x + (y - 35).abs() * 3 / 2 - 48).abs();
            let on = (18..=52).contains(&y) && x > 15;
            if on && far < 6 { [255; 4] } else if on && far < 12 { [0, 0, 0, 255] } else { [14, 15, 19, 40] }
        }).collect();
        api.set_cut_image(slint::Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&pixels, 70, 70)));
        api.set_cut_can_undo(true);
        if state == "picture-recording" {
            api.set_mode(Mode::Recording);
        }
        if state == "picture-problem" {
            api.set_cut_problem("What is left is almost one color. Bring back some of what is around it.".into());
        }
        api.set_view(View::Picture);
    }
    if state.starts_with("editor") {
        let kinds = [
            (StepKind::Move, "Move mouse", "to 812, 604", "0 ms"), (StepKind::Click, "Click left", "at 812, 604", "120 ms"),
            (StepKind::Key, "Hold W", "", "340 ms"), (StepKind::Camera, "Turn camera", "by 412, -36", "16 ms"),
            (StepKind::Key, "Release W", "", "1.64 s"), (StepKind::Scroll, "Scroll down", "3 notches", "80 ms"),
        ];
        let n = match state { "editor-big" => 20_000, "editor-empty" => 0, _ => 24 };
        api.set_adding((state == "editor-adding") as i32);
        api.set_rows(list((0..n).map(|i| {
            let (kind, title, detail, wait) = kinds[i % 6];
            StepRow { kind, title: title.into(), detail: detail.into(), wait: wait.into(), selected: state != "editor-wait" && (i == 1 || i == 2), ..Default::default() }
        }).collect()));
        if state == "editor-wait" {
            let rows = api.get_rows();
            let art = |i: i32| if (i % 120 - 60).abs() + (i / 120 - 20).abs() * 2 < 40 { [250, 180, 60, 255] } else { [0; 4] };
            let art = SharedPixelBuffer::clone_from_slice(&(0..120 * 40).flat_map(art).collect::<Vec<u8>>(), 120, 40);
            let color = StepRow { kind: StepKind::Color, title: "Wait for color".into(), detail: "#3FBF5A at 812, 604".into(), color: slint::Color::from_rgb_u8(63, 191, 90), selected: true, ..rows.row_data(0).unwrap() };
            rows.set_row_data(3, StepRow { kind: StepKind::Picture, title: "Wait for picture".into(), detail: "120 x 40".into(), color: Default::default(), selected: false, picture: slint::Image::from_rgba8(art), ..color.clone() });
            rows.set_row_data(1, color);
            (api.set_has_watch(true), api.set_watch_selected(true), api.set_picture_selected(true), api.set_give_up(60));
        }
        (api.set_selected_rows(if state == "editor-wait" { 1 } else { n.min(2) as i32 }), api.set_can_undo(true), api.set_view(View::Editor));
    }
}

/// A window that is never shown, with a clock that only moves when told
struct Hidden(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);
impl Platform for Hidden {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.1.get()
    }
}

struct Test {
    app: App,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Test {
    fn new() -> Test {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Hidden(window.clone(), clock.clone()))).unwrap();
        let app = App::new().unwrap();
        app.show().unwrap();
        Test { app, window, clock }
    }
    /// Lets animations and timers run for this long
    fn wait(&self, ms: u64) {
        for _ in 0..ms.div_ceil(10) {
            self.clock.set(self.clock.get() + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    }
    /// Gives the window the size it asks for, as Windows would
    fn fit(&self) {
        for _ in 0..3 {
            let api = self.app.global::<Api>();
            let small = api.get_compact() && api.get_view() == View::Main;
            let w = if api.get_strip() { 440.0 } else if small { 280.0 } else { 520.0 };
            self.window.set_size(slint::WindowSize::Logical(LogicalSize::new(w, self.app.get_fit_height())));
            self.wait(200);
            self.app.window().take_snapshot().unwrap(); // Creates what became visible
        }
    }
    fn send(&self, e: WindowEvent) {
        self.app.window().dispatch_event(e);
        self.wait(10);
    }
    fn key(&self, text: &str) {
        self.send(WindowEvent::KeyPressed { text: text.into() });
        self.send(WindowEvent::KeyReleased { text: text.into() });
    }
    fn typed(&self, text: &str) {
        text.chars().for_each(|c| self.key(&c.to_string()));
    }
    fn hover(&self, x: f32, y: f32) {
        self.send(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
    }
    fn press(&self, x: f32, y: f32) {
        self.hover(x, y);
        self.send(WindowEvent::PointerPressed { position: LogicalPosition::new(x, y), button: PointerEventButton::Left });
    }
    /// Draws what changed and tells how many pixels that was
    fn painted(&self) -> u32 {
        let size = self.app.window().size();
        let mut area = 0;
        self.window.draw_if_needed(|r| {
            let mut buffer = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
            area = r.render(&mut buffer, size.width as usize).iter().map(|(_, s)| s.width * s.height).sum();
        });
        area
    }
    fn click(&self, x: f32, y: f32) {
        self.press(x, y);
        self.send(WindowEvent::PointerReleased { position: LogicalPosition::new(x, y), button: PointerEventButton::Left });
        self.wait(200);
        self.app.window().take_snapshot().unwrap();
    }
    fn shot(&self, file: &str) {
        let p = self.app.window().take_snapshot().unwrap();
        std::fs::write(file, png(p.width(), p.height(), p.as_bytes())).unwrap();
    }
}

/// The smallest valid PNG: the pixels are stored as they are
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = vec![];
    for line in rgba.chunks(w as usize * 4) {
        raw.push(0);
        raw.extend(line);
    }
    let mut z = vec![0x78, 1];
    let blocks = raw.chunks(65535).count();
    for (i, b) in raw.chunks(65535).enumerate() {
        z.push((i + 1 == blocks) as u8);
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend(b);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &x| ((a + x as u32) % 65521, (a + x as u32 + b) % 65521));
    z.extend((b << 16 | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let head = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 6, 0, 0, 0]].concat();
    for (name, data) in [(b"IHDR", &head), (b"IDAT", &z), (b"IEND", &vec![])] {
        let body = [&name[..], data].concat();
        let crc = !body.iter().fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, |c, _| c >> 1 ^ (0xEDB88320 & (c & 1).wrapping_neg())));
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(body);
        out.extend(crc.to_be_bytes());
    }
    out
}

/// Clicks and types through the hidden window and looks at what comes out
fn check() {
    let t = Test::new();
    let api = t.app.global::<Api>();
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    macro_rules! watch {
        ($($on:ident($($a:ident),*))*) => {$({
            let log = log.clone();
            api.$on(move |$($a),*| log.borrow_mut().push([stringify!($on)[3..].to_string(), $($a.to_string()),*].join(" ")));
        })*};
    }
    watch! {
        on_record() on_play() on_pause() on_options_changed() on_select(i) on_rename(i, n) on_delete(i) on_row_clicked(i, s, c)
        on_select_all() on_delete_rows() on_set_wait(ms) on_add_click() on_add_key() on_add_watch(p) on_set_give_up(s) on_set_go_on(b) on_edit_picture()
        on_cut_drag(x, y) on_cut_release() on_cut_background() on_cut_reset() on_cut_undo() on_cut_done() on_cut_cancel() on_undo() on_redo() on_toggle_clicker()
        on_change_hotkey(i) on_settings_changed() on_test_webhook() on_drag() on_minimize() on_close() on_import()
    }
    let took = || std::mem::take(&mut *log.borrow_mut());
    let ctrl = |key: &str| {
        t.send(WindowEvent::KeyPressed { text: Key::Control.into() });
        t.key(key);
        t.send(WindowEvent::KeyReleased { text: Key::Control.into() });
    };
    let special = |k: Key| t.key(&SharedString::from(k));

    // Moving the window: the press must not stay stuck when Windows swallows the release
    fill(&t.app, "idle");
    t.fit();
    t.press(200., 32.);
    assert_eq!(took(), ["drag"]);
    t.click(260., 158.);
    assert_eq!(took(), ["play"]);

    // Numbers are good at any moment, also when typed wrong
    t.click(440., 212.);
    for (typed, times) in [("0", 1), ("25", 25), ("999999", 100_000)] {
        ctrl("a");
        t.typed(typed);
        assert_eq!(api.get_repeat_times(), times, "{typed}");
    }
    took();
    t.click(216., 264.);
    assert_eq!((api.get_speed(), took()), (1.1, vec!["options_changed".to_string()]));
    t.click(116., 264.);
    t.click(116., 264.);
    assert_eq!(api.get_speed(), 0.9);
    t.click(165., 264.);
    for (typed, speed) in [("55", 10.0), ("0.001", 0.1), ("2.5", 2.5)] {
        ctrl("a");
        t.typed(typed);
        assert_eq!(api.get_speed(), speed, "{typed}");
    }
    t.click(334., 212.);
    assert_eq!(api.get_repeat(), 3);
    t.click(460., 264.);
    assert!(!api.get_follow_window());
    took();

    // Macro list
    t.click(100., 456.);
    assert_eq!(took(), ["select 2"]);
    t.click(460., 376.);
    t.wait(3100);
    t.fit();
    t.click(460., 376.);
    assert!(took().is_empty(), "the question goes away after 3 seconds");
    t.click(448., 376.);
    assert_eq!(took(), ["delete 0"]);
    t.click(428., 376.);
    t.typed("Lava");
    special(Key::Return);
    assert_eq!(took(), ["rename 0 Lava"]);
    t.click(428., 376.);
    t.typed("Nope");
    special(Key::Escape);
    assert!(took().is_empty());
    t.click(428., 376.);
    t.typed("Left");
    t.click(260., 90.);
    t.click(260., 158.);
    assert_eq!(took(), ["rename 0 Left", "play"]);
    special(Key::DownArrow);
    t.click(100., 376.);
    took();
    special(Key::DownArrow);
    assert_eq!(took(), ["select 1"]);

    // While playing nothing can be changed, and a new second only repaints a small part
    api.set_repeat(1);
    fill(&t.app, "playing");
    t.fit();
    for (x, y) in [(120., 212.), (440., 212.), (216., 264.), (460., 264.), (100., 456.), (100., 158.), (370., 612.)] {
        t.click(x, y);
    }
    assert!(took().is_empty());
    t.wait(500);
    t.painted();
    assert!(!t.app.window().has_active_animations());
    t.wait(5000);
    assert_eq!(t.painted(), 0, "idle draws nothing");
    api.set_time("00:04:38".into());
    api.set_progress(0.28);
    t.wait(10);
    let area = t.painted();
    println!("one second repaints {area} pixels of {}", 520 * 700);
    assert!(area > 0 && area < 440 * 60);

    // The editor only asks for the rows it shows
    fill(&t.app, "idle");
    api.set_mode(Mode::Idle);
    let asked = Rc::new(Cell::new(0));
    api.set_rows(ModelRc::new(Counted(asked.clone())));
    api.set_view(View::Editor);
    t.fit();
    println!("the editor read {} of 20,000 rows", asked.get());
    assert!(asked.get() < 200);
    t.click(200., 212.);
    special(Key::DownArrow);
    t.send(WindowEvent::KeyPressed { text: Key::Shift.into() });
    special(Key::DownArrow);
    t.send(WindowEvent::KeyReleased { text: Key::Shift.into() });
    special(Key::End);
    ctrl("a");
    assert_eq!(took(), ["row_clicked 1 false false", "row_clicked 2 false false", "row_clicked 3 true false", "row_clicked 19999 false false", "select_all"]);
    special(Key::Delete);
    ctrl("z");
    assert!(took().is_empty(), "nothing selected, nothing to undo");
    (api.set_selected_rows(3), api.set_can_undo(true), api.set_can_redo(true));
    special(Key::Delete);
    ctrl("z");
    ctrl("y");
    assert_eq!(took(), ["delete_rows", "undo", "redo"]);
    t.click(120., 556.);
    t.typed("250");
    special(Key::Delete);
    special(Key::Return);
    t.click(204., 556.);
    assert_eq!(took(), ["set_wait 250", "set_wait 250"], "Delete in the field must not delete steps");
    t.click(344., 556.);
    t.click(438., 556.);
    assert_eq!(took(), ["add_click", "add_key"]);
    t.click(350., 608.);
    t.click(440., 608.);
    assert_eq!(took(), ["add_watch false", "add_watch true"]);
    // The row for giving up, which moves the others up
    (api.set_has_watch(true), api.set_watch_selected(true), api.set_give_up(60), api.set_selected_rows(1));
    t.wait(10);
    t.click(150., 608.);
    ctrl("a");
    t.typed("5");
    special(Key::Return);
    t.click(440., 608.);
    assert_eq!(took(), ["set_give_up 5", "set_go_on true"]);
    // Another line has another number
    t.click(150., 608.);
    t.click(200., 252.);
    api.set_give_up(30);
    t.wait(10);
    t.click(150., 608.);
    special(Key::Return);
    assert_eq!(took().last().unwrap(), "set_give_up 30");
    api.set_has_watch(false);
    t.wait(10);
    api.set_adding(2);
    t.wait(10);
    special(Key::Delete);
    special(Key::Escape);
    assert!(took().is_empty() && api.get_view() == View::Editor, "the key that is being added does nothing else");
    api.set_adding(1);
    t.wait(10);
    special(Key::Escape);
    assert_eq!(took(), ["add_click"], "Escape cancels");
    api.set_adding(0);
    t.wait(10);
    special(Key::Escape);
    assert!(api.get_view() == View::Main);

    // The picture editor: 70 pixels in 304, so each is 4.34 large, and the picture is in the middle
    fill(&t.app, "picture");
    t.fit();
    let at = Rc::new(RefCell::new(vec![]));
    let pressed = at.clone();
    api.on_cut_press(move |x, y, radius, keep| pressed.borrow_mut().push((x.round() as i32, y.round() as i32, radius > 2.0 && radius < 2.5, keep)));
    t.shot(&std::env::temp_dir().join("retrack-picture.png").to_string_lossy());
    took();
    t.press(260., 292.);
    t.hover(303.4, 292.);
    t.send(WindowEvent::PointerReleased { position: LogicalPosition::new(303.4, 292.), button: PointerEventButton::Left });
    let log = took();
    assert_eq!((log.len(), log[0].starts_with("cut_drag 44.99") || log[0].starts_with("cut_drag 45"), log[1].as_str()), (2, true, "cut_release"), "{log:?}");
    assert_eq!(at.borrow_mut().pop().unwrap(), (35, 35, true, false));
    took();
    t.click(126., 512.);
    special(Key::Return);
    assert_eq!(took(), ["cut_background", "cut_done"]);
    for (key, name) in [(Key::Return, "cut_done"), (Key::Escape, "cut_cancel")] {
        special(key);
        assert_eq!(took(), [name]);
    }
    ctrl("z");
    assert_eq!(took(), ["cut_undo"]);
    api.set_view(View::Main);
    t.fit();
    took();

    // The compact bar: open, record, play, repeat or pause, clicker, settings, full view
    let tool = |i: usize| t.click(26.0 + 38.0 * i as f32, 52.0);
    took();
    fill(&t.app, "compact");
    t.fit();
    (0..5).for_each(tool);
    assert_eq!(took(), ["import", "record", "play", "options_changed", "toggle_clicker"]);
    assert_eq!(api.get_repeat(), 0, "repeat was on, so it goes off");
    tool(3);
    assert_eq!((api.get_repeat(), took()), (3, vec!["options_changed".to_string()]));
    fill(&t.app, "compact-playing");
    t.fit();
    (0..6).for_each(tool);
    assert_eq!(took(), ["play", "pause"], "the rest is off while playing");
    fill(&t.app, "compact-recording");
    t.fit();
    (0..6).for_each(tool);
    assert_eq!(took(), ["record"]);
    api.set_mode(Mode::Idle);
    tool(5);
    assert!(api.get_view() == View::Settings);
    t.fit();
    api.set_view(View::Main);
    t.fit();
    tool(6);
    assert!(!api.get_compact());
    took();

    // The keyboard reaches everything: Tab, then Space
    t.fit();
    let mut reached = vec![];
    for n in 1..40 {
        // Another view and back starts from the top again
        api.set_compact(false);
        for view in [View::Settings, View::Main] {
            api.set_view(view);
            t.wait(10);
            t.painted();
        }
        (0..n).for_each(|_| special(Key::Tab));
        t.typed("  ");
        reached.extend(took());
    }
    reached.dedup();
    println!("reached with Tab and Space: {}", reached.join(", "));
    for name in ["minimize", "close", "record", "play", "toggle_clicker", "delete 0"] {
        assert!(reached.iter().any(|r| r == name), "{name}");
    }
    println!("all good");
}

/// 20,000 steps that count how often they are read
struct Counted(Rc<Cell<usize>>);
impl Model for Counted {
    type Data = StepRow;
    fn row_count(&self) -> usize {
        20_000
    }
    fn row_data(&self, i: usize) -> Option<StepRow> {
        self.0.set(self.0.get() + 1);
        Some(StepRow { title: i.to_string().into(), ..Default::default() })
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &()
    }
}

#[test]
fn window_works() {
    check();
}

#[test]
fn a_small_screen_scrolls() {
    let t = Test::new();
    fill(&t.app, "settings");
    let api = t.app.global::<Api>();
    t.fit();
    let whole = t.app.get_fit_height();
    api.set_room(600.);
    t.wait(50);
    t.fit();
    assert_eq!(t.app.get_fit_height(), 600.);
    assert!(whole > 600.);
    for _ in 0..20 {
        t.send(WindowEvent::PointerScrolled { position: LogicalPosition::new(260., 560.), delta_x: 0., delta_y: -60. });
        t.wait(20);
    }
    t.shot(&std::env::temp_dir().join("retrack-scrolled.png").to_string_lossy());
    // Done is in its place above the bottom
    t.click(466., 600. - 44.);
    assert!(api.get_view() == View::Main);
}

#[test]
fn the_wheel_over_a_list_reaches_the_rest_of_the_page() {
    let t = Test::new();
    fill(&t.app, "editor-big");
    let api = t.app.global::<Api>();
    api.set_room(400.);
    t.wait(50);
    t.fit();
    api.set_rows(list((0..24).map(|i| StepRow { title: i.to_string().into(), ..Default::default() }).collect::<Vec<_>>()));
    let clicked = Rc::new(Cell::new(0));
    let count = clicked.clone();
    api.on_add_click(move || count.set(count.get() + 1));
    let wheel = |delta_y| {
        for _ in 0..40 {
            t.send(WindowEvent::PointerScrolled { position: LogicalPosition::new(200., 300.), delta_x: 0., delta_y });
            t.wait(250);
        }
    };
    wheel(-60.);
    t.shot(&std::env::temp_dir().join("retrack-wheel.png").to_string_lossy());
    // 268 further down than in a high window
    t.click(344., 556. - 268.);
    assert_eq!(clicked.get(), 1);
    wheel(60.);
    t.click(344., 556. - 268.);
    assert_eq!(clicked.get(), 1, "back at the top");
}

#[test]
fn the_wheel_also_works_while_the_rows_are_off() {
    let t = Test::new();
    fill(&t.app, "editor-adding");
    let api = t.app.global::<Api>();
    api.set_adding(1);
    api.set_room(400.);
    t.wait(50);
    t.fit();
    let cancelled = Rc::new(Cell::new(false));
    let seen = cancelled.clone();
    api.on_add_click(move || seen.set(true));
    for _ in 0..40 {
        t.send(WindowEvent::PointerScrolled { position: LogicalPosition::new(200., 300.), delta_x: 0., delta_y: -60. });
        t.wait(50);
    }
    t.shot(&std::env::temp_dir().join("retrack-off.png").to_string_lossy());
    for y in (200..360).step_by(20) {
        t.click(440., y as f32);
    }
    assert!(cancelled.get());
}

#[test]
fn the_page_starts_at_the_top_again() {
    let t = Test::new();
    fill(&t.app, "settings");
    let api = t.app.global::<Api>();
    let top = |name: &str| {
        t.wait(700);
        t.fit();
        let file = std::env::temp_dir().join(format!("retrack-top-{name}.png")).to_string_lossy().into_owned();
        t.shot(&file);
        std::fs::read(file).unwrap()
    };
    let down = || for _ in 0..20 {
        t.send(WindowEvent::PointerScrolled { position: LogicalPosition::new(10., 300.), delta_x: 0., delta_y: -60. });
        t.wait(100);
    };
    let whole = top("whole");
    api.set_room(400.);
    let start = top("start");
    down();
    assert!(top("down") != start);
    // Through the strip and back
    api.set_strip(true);
    t.fit();
    t.shot(&std::env::temp_dir().join("retrack-top-between.png").to_string_lossy());
    api.set_strip(false);
    assert!(top("strip") == start);
    // To a larger screen
    down();
    api.set_room(10000.);
    assert!(top("large") == whole);
}

#[test]
fn a_long_word_does_not_push_the_page_away() {
    let t = Test::new();
    fill(&t.app, "idle");
    let api = t.app.global::<Api>();
    api.set_notice(format!("Imported {}.", "long_name_".repeat(14)).into());
    t.wait(50);
    t.fit();
    let recorded = Rc::new(Cell::new(false));
    let seen = recorded.clone();
    api.on_record(move || seen.set(true));
    t.shot(&std::env::temp_dir().join("retrack-word.png").to_string_lossy());
    let more = t.app.get_fit_height() - 656.;
    t.click(60., 158. + more);
    assert!(recorded.get() && more > 60.);
}

#[test]
fn tab_shows_the_whole_button() {
    let t = Test::new();
    fill(&t.app, "editor-wait");
    t.app.global::<Api>().set_room(400.);
    t.wait(50);
    t.fit();
    for n in 1..=16 {
        t.key(&SharedString::from(Key::Tab));
        t.wait(600);
        if n >= 9 {
            t.shot(&std::env::temp_dir().join(format!("retrack-tab-{n}.png")).to_string_lossy());
        }
    }
}

#[test]
fn a_long_error_fits_in_the_strip() {
    let t = Test::new();
    fill(&t.app, "strip-error");
    t.fit();
    assert!(t.app.get_fit_height() > 72.);
    t.shot(&std::env::temp_dir().join("retrack-strip.png").to_string_lossy());
    t.app.global::<Api>().set_notice("Short.".into());
    t.fit();
    assert_eq!(t.app.get_fit_height(), 72.);
}

#[test]
fn leaving_a_view_is_told() {
    let t = Test::new();
    let left = Rc::new(Cell::new(0));
    let api = t.app.global::<Api>();
    fill(&t.app, "settings");
    t.fit();
    t.wait(50);
    let count = left.clone();
    api.on_view_changed(move || count.set(count.get() + 1));
    t.click(466., t.app.get_fit_height() - 44.);
    t.wait(50);
    assert!(api.get_view() == View::Main && left.get() == 1);
}

#[test]
fn rows_that_change_are_not_mixed_up() {
    let t = Test::new();
    let api = t.app.global::<Api>();
    fill(&t.app, "idle");
    t.fit();
    // The file is gone, so select does nothing here
    t.hover(300., 456.);
    t.wait(50);
    t.click(396., 456.);
    assert!(api.get_view() == View::Main, "opened another macro");
    let renamed = Rc::new(Cell::new(false));
    let seen = renamed.clone();
    api.on_rename(move |_, _| seen.set(true));
    t.hover(300., 376.);
    t.click(428., 376.);
    t.typed("Z");
    let mut items: Vec<MacroItem> = api.get_macros().iter().collect();
    items.insert(0, MacroItem { name: "Macro".into(), ..Default::default() });
    api.set_macros(list(items));
    t.wait(50);
    t.fit();
    t.typed("Z");
    t.key(&SharedString::from(Key::Return));
    assert!(!renamed.get(), "renamed the new macro");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let state = args.first().map_or("idle", |s| s);
    if state == "check" {
        return check();
    }
    if !STATES.split(' ').any(|s| s == state) {
        println!("Pick one of: {STATES}");
        return;
    }
    if let Some(file) = args.iter().position(|a| a == "--shot").and_then(|i| args.get(i + 1)) {
        let t = Test::new();
        fill(&t.app, state);
        t.wait(50);
        t.fit();
        for a in args.windows(2).filter(|a| a[0] == "--click" || a[0] == "--hover") {
            let (x, y) = a[1].split_once(',').unwrap();
            let (x, y) = (x.parse().unwrap(), y.parse().unwrap());
            if a[0] == "--click" { t.click(x, y) } else { t.hover(x, y) }
            t.wait(700);
            t.fit();
        }
        if let Some(n) = args.iter().position(|a| a == "--tab").and_then(|i| args.get(i + 1)) {
            (0..n.parse().unwrap()).for_each(|_| t.key(&SharedString::from(Key::Tab)));
            t.wait(200);
        }
        t.shot(file);
        return;
    }
    let app = App::new().unwrap();
    fill(&app, if state == "tour" { "idle" } else { state });
    app.global::<Api>().on_close(|| slint::quit_event_loop().unwrap());
    let (tour, weak, step) = (slint::Timer::default(), app.as_weak(), Cell::new(0));
    if state == "tour" {
        tour.start(slint::TimerMode::Repeated, Duration::from_millis(400), move || {
            let app = weak.unwrap();
            let states = ["idle", "editor", "settings", "error", "strip", "idle", "empty"];
            let (i, size) = (step.get(), app.window().size());
            println!("{}: {} x {}, asked for {}", states[i], size.width, size.height, app.get_fit_height());
            step.set(i + 1);
            let Some(next) = states.get(i + 1) else { return slint::quit_event_loop().unwrap() };
            let api = app.global::<Api>();
            (api.set_view(View::Main), api.set_mode(Mode::Idle), api.set_notice("".into()));
            fill(&app, next);
        });
    }
    app.run().unwrap();
}
