//! Joins the window and the engine.
use crate::{steps::Steps, text, win};
use engine::capture::Capture;
use engine::clicker::{ClickOptions, Clicker};
use engine::hotkeys::{self, Hotkeys};
use engine::library::{Entry, Library};
use engine::cutout::Cutout;
use engine::look::{Finder, Picture};
use engine::model::{Button, Look, Macro, Watch};
use engine::pick::{Pick, Picked, Picker};
use engine::play::{End, PlayOptions, Player, Progress, Repeat};
use engine::record::{CLICK_IT, CLICKED, NOTHING, RecordOptions, Recorder};
use engine::settings::{HOTKEYS, Settings};
use engine::screenshot::{self, Screenshot};
use engine::webhook::{self, Message};
use engine::{edit, format, target};
use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use std::any::Any;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ui::{Api, App, HotkeyRow, MacroItem, Mode, View};

const UNDO_LIMIT: usize = 100;
/// Shortest time between Discord messages. It refuses more than about 30 a minute.
const MESSAGE_GAP: Duration = Duration::from_secs(10);
const HOTKEY_LABELS: [&str; HOTKEYS] = ["Record", "Play or stop", "Pause", "Auto clicker", "Add a wait while recording"];

enum Job {
    Idle,
    Recording(Recorder, Instant),
    /// told: runs and playing time at the last Discord update
    Playing { player: Player, paused: bool, name: String, told: (u32, Duration) },
    Clicking(Clicker, Instant),
}

/// What the user is asked for
#[derive(Clone, Copy, PartialEq)]
enum Waiting {
    Hotkey(usize),
    Spot,
    AddClick,
    AddKey,
    AddColor,
    AddPicture,
    /// A color or picture, for the macro that is being recorded
    WhileRecording,
    /// Done or Cancel for a picture that is already in the macro
    EditPicture(usize),
}

pub struct State {
    app: App,
    settings: Settings,
    settings_file: PathBuf,
    folder: PathBuf,
    library: Library,
    list: Vec<Entry>,
    /// The open macro and its file
    open: Option<(Entry, Arc<Macro>)>,
    undo: Vec<Arc<Macro>>,
    redo: Vec<Arc<Macro>>,
    steps: Rc<Steps>,
    job: Job,
    /// Counts playbacks, so an old one that ends late is ignored
    run: u64,
    /// With the Capture or Picker that waits. Dropping it cancels.
    waiting: Option<(Waiting, Box<dyn Any>)>,
    /// The picture that is open in the picture editor
    cut: Option<Cutout>,
    /// Where that picture was picked
    cut_at: (i32, i32),
    /// What picture_hint said last, and when
    hint: (usize, Instant),
    /// The game that gets the keyboard back when the picture editor closes
    game: isize,
    hotkeys: Hotkeys,
    taken: Vec<usize>,
    timer: Timer,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs on the window's thread with the state. Waits its turn if the state is in use.
pub fn with(f: impl FnOnce(&mut State) + 'static) {
    STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut state) => {
            if let Some(s) = state.as_mut() {
                f(s);
            }
        }
        Err(_) => {
            Timer::single_shot(Duration::ZERO, move || with(f));
        }
    });
}

/// The same, from any thread
fn later(f: impl FnOnce(&mut State) + Send + 'static) {
    // Fails only when the program is closing
    let _ = slint::invoke_from_event_loop(move || with(f));
}

pub fn start(app: App, folder: &Path) -> std::io::Result<()> {
    let settings_file = folder.join("settings.json");
    let settings = Settings::load(&settings_file)?;
    let macros = folder.join("macros");
    let library = Library::open(&macros)?;
    let hotkeys = Hotkeys::start(|i| {
        later(move |s| match i {
            0 => s.record(),
            1 => s.play(),
            2 => s.pause(),
            3 => s.toggle_clicker(),
            _ => s.pick_while_recording(),
        })
    });
    let steps = Rc::new(Steps::default());
    app.global::<Api>().set_rows(ModelRc::from(steps.clone()));
    let mut s = State {
        app, settings, settings_file, folder: macros, library, steps, hotkeys,
        list: vec![], open: None, undo: vec![], redo: vec![], job: Job::Idle, run: 0,
        waiting: None, cut: None, cut_at: (0, 0), hint: (NOTHING, Instant::now()), game: 0, taken: vec![], timer: Timer::default(),
    };
    s.show_settings();
    s.set_hotkeys();
    s.reload();
    let last = s.list.iter().position(|e| e.name == s.settings.last_macro).or((!s.list.is_empty()).then_some(0));
    if let Some(i) = last {
        s.select(i);
    }
    STATE.with(|cell| *cell.borrow_mut() = Some(s));
    Ok(())
}

/// Stops everything before the program ends
pub fn finish() {
    if let Some(mut s) = STATE.with(|cell| cell.borrow_mut().take()) {
        s.waiting = None;
        s.read_typed();
        match std::mem::replace(&mut s.job, Job::Idle) {
            // A recording is worth keeping
            Job::Recording(r, _) => s.keep(r.stop()),
            Job::Playing { player, .. } => player.stop(),
            Job::Clicking(c, _) => c.stop(),
            Job::Idle => {}
        }
        let at = s.app.window().position();
        // A minimized window is far outside
        if win::on_a_screen(at.x, at.y) {
            s.settings.window = Some((at.x, at.y));
        }
        s.save_settings();
    }
}

impl State {
    fn api(&self) -> Api<'_> {
        self.app.global::<Api>()
    }

    fn idle(&self) -> bool {
        matches!(self.job, Job::Idle) && self.waiting.is_none()
    }

    pub fn window_at(&self) -> Option<(i32, i32)> {
        self.settings.window.filter(|&(x, y)| win::on_a_screen(x, y))
    }

    fn say(&self, text: impl Into<SharedString>) {
        self.api().set_notice(text.into());
        self.api().set_notice_is_error(false);
    }

    fn fail(&self, text: impl Into<SharedString>) {
        self.api().set_notice(text.into());
        self.api().set_notice_is_error(true);
    }

    pub fn dismiss(&mut self) {
        self.say("");
    }

    // ---- running ----

    /// Shows that something runs, and keeps the numbers up to date
    fn running(&mut self, mode: Mode) {
        let api = self.api();
        api.set_mode(mode);
        api.set_time(text::clock(Duration::ZERO).into());
        api.set_count("".into());
        api.set_progress(0.0);
        self.say("");
        if self.settings.compact {
            self.api().set_view(View::Main);
        } else if self.settings.strip {
            self.api().set_strip(true);
        }
        win::no_focus(true);
        self.tick();
        self.timer.start(TimerMode::Repeated, Duration::from_millis(250), || {
            with(|s| {
                s.tick();
                s.picture_hint();
                s.update_discord();
            })
        });
    }

    fn stopped(&mut self) {
        self.job = Job::Idle;
        self.hotkeys.without_held();
        self.timer.stop();
        self.api().set_mode(Mode::Idle);
        if self.settings.strip {
            self.api().set_strip(false);
        }
        win::no_focus(false);
        screenshot::leave_out(win::hwnd() as isize, false);
    }

    /// Tells the user to click the picture that was just picked, and that the click was seen
    fn picture_hint(&mut self) {
        let Job::Recording(r, _) = &self.job else { return };
        let hint = r.hint();
        if hint != self.hint.0 {
            self.hint = (hint, Instant::now());
            // An error stays until something else is said
            if hint == NOTHING && self.api().get_notice_is_error() {
                return;
            }
            self.say(match hint {
                CLICK_IT => "Now click the picture to continue",
                CLICKED => "Got it, the macro will click this picture",
                _ => "",
            });
        } else if hint == CLICKED && !self.api().get_notice_is_error() && !self.api().get_notice().is_empty() && self.hint.1.elapsed() > Duration::from_secs(4) {
            self.say("");
        }
    }

    /// Sends a Discord update when it is time for one
    fn update_discord(&mut self) {
        let set = &self.settings;
        let every_run = set.webhook_when == 1;
        let gap = if every_run { MESSAGE_GAP } else { Duration::from_secs(set.webhook_minutes as u64 * 60) };
        let Job::Playing { player, told, .. } = &mut self.job else { return };
        let p = player.progress();
        // After the last run the finished message comes instead
        let last = p.loops >= match set.repeat { 0 => 1, 1 => set.repeat_times as u32, _ => u32::MAX };
        if set.webhook_when == 0 || last || p.elapsed < told.1 + gap || (every_run && p.loops == told.0) {
            return;
        }
        *told = (p.loops, p.elapsed);
        let mut run = self.run_length();
        // Nobody knows how long it will wait for the screen, so go by the runs so far
        let watches = self.open.as_ref().is_some_and(|(_, m)| m.watches());
        if watches {
            run = p.elapsed.div_f32(p.loops.max(1) as f32 + p.position);
        }
        let left = match set.repeat {
            1 if !watches || p.loops > 0 => ("Ends", run.saturating_mul(set.repeat_times as u32).saturating_sub(p.elapsed)),
            2 => ("Ends", Duration::from_secs(set.repeat_minutes as u64 * 60).saturating_sub(p.elapsed)),
            _ if every_run => ("Next update", run.mul_f32(1.0 - p.position.clamp(0.0, 1.0)).max(gap)),
            _ => ("Next update", gap),
        };
        let message = Message {
            title: if every_run {
                format!("Loop Finished #{}", text::number(p.loops as u64))
            } else {
                format!("Still Playing Loop #{}", text::number(p.loops as u64 + 1))
            },
            text: countdown(left.0, left.1),
            facts: total_time(p),
            ..Default::default()
        };
        let target = self.open.as_ref().and_then(|(_, m)| m.target.clone());
        let picture = self.wants_picture().then(|| win::hwnd() as isize);
        self.tell_discord(message, move || picture.map(|ours| screenshot::take(target.as_ref(), ours)));
    }

    /// How long one run of the open macro takes at this speed
    fn run_length(&self) -> Duration {
        let micros = self.open.as_ref().map_or(0, |(_, m)| m.duration());
        Duration::from_micros((micros as f64 / self.settings.speed as f64) as u64)
    }

    fn tick(&self) {
        let api = self.api();
        let (time, count, progress) = match &self.job {
            Job::Idle => return,
            Job::Recording(r, since) => {
                let hint = self.settings.hotkeys[4].map(|k| format!("  ·  {} adds a wait", hotkeys::name(k)));
                (since.elapsed(), text::count(r.count() as u64, "step") + &hint.unwrap_or_default(), 0.0)
            }
            Job::Clicking(c, since) => (since.elapsed(), text::count(c.count(), "click"), 0.0),
            Job::Playing { player, .. } => {
                let p = player.progress();
                let run = text::number(p.loops as u64 + 1);
                let count = match self.settings.repeat {
                    0 => String::new(),
                    1 => format!("Loop {} of {}", text::number((p.loops as u64 + 1).min(self.settings.repeat_times as u64)), text::number(self.settings.repeat_times as u64)),
                    _ => format!("Loop {run}"),
                };
                let count = if p.waiting { "Waiting for the screen".into() } else { count };
                (p.elapsed, count, p.position)
            }
        };
        api.set_time(text::clock(time).into());
        api.set_count(count.into());
        api.set_progress(progress);
    }

    pub fn record(&mut self) {
        if self.waiting.is_some() {
            return;
        }
        // One that another program uses does nothing here, so it is recorded like any key
        let ours = |ids: &[usize]| -> Vec<usize> { ids.iter().copied().filter(|i| !self.taken.contains(i)).collect() };
        let (all, with_shift) = (ours(&[0, 1, 2, 3, 4]), ours(&[0, 4]));
        match std::mem::replace(&mut self.job, Job::Idle) {
            Job::Recording(r, _) => {
                let m = r.stop();
                self.stopped();
                self.keep(m);
            }
            Job::Idle => {
                let options = RecordOptions {
                    follow_window: self.settings.follow_window,
                    ignore: all.iter().filter_map(|&i| self.settings.hotkeys[i]).collect(),
                    with_shift: with_shift.iter().filter_map(|&i| self.settings.hotkeys[i]).collect(),
                };
                match Recorder::start(options) {
                    Ok(r) => {
                        self.hotkeys.with_shift_and_ctrl(&with_shift);
                        // Or the first Space for the game would press our stop button
                        win::give_focus_away();
                        self.hint = (NOTHING, Instant::now());
                        self.job = Job::Recording(r, Instant::now());
                        self.api().set_view(View::Main);
                        self.running(Mode::Recording);
                    }
                    Err(e) => self.fail(format!("Could not start recording: {e}")),
                }
            }
            other => self.job = other,
        }
    }

    /// Stops the recording for a moment to pick what the macro has to wait for here
    fn pick_while_recording(&mut self) {
        let Job::Recording(r, _) = &self.job else { return };
        if self.waiting.is_some() {
            return;
        }
        r.pause();
        // Asked now, because once the picker closes our own window can be in front
        self.game = win::front();
        let done = move |p| later(move |s| s.got_pick(Waiting::WhileRecording, p));
        let picker = Picker::start(Pick::Either, r.target().cloned(), win::hwnd() as isize, done);
        self.waiting = Some((Waiting::WhileRecording, Box::new(picker)));
        self.say("");
    }

    fn keep(&mut self, mut m: Macro) {
        if m.steps.is_empty() {
            self.say("Nothing was recorded.");
            return;
        }
        edit::simplify(&mut m);
        loop {
            match self.library.add("Macro", &m) {
                Ok(e) => return self.added(e, m),
                Err(e) => {
                    let text = format!("Could not save the recording: {e}");
                    if !win::error(&format!("{text}\n\nFix this, then press Yes to try again. No throws the recording away."), true) {
                        return self.fail(text);
                    }
                }
            }
        }
    }

    pub fn play(&mut self) {
        match &self.job {
            Job::Playing { player, .. } => {
                player.stop();
                return;
            }
            Job::Idle if self.waiting.is_none() => {}
            _ => return,
        }
        self.read_typed();
        let Some((entry, m)) = &self.open else {
            self.say("Record a macro first.");
            return;
        };
        if m.steps.is_empty() {
            self.say("This macro has no steps.");
            return;
        }
        let set = &self.settings;
        let options = PlayOptions {
            repeat: match set.repeat {
                0 => Repeat::Once,
                1 => Repeat::Times(set.repeat_times as u32),
                2 => Repeat::For(Duration::from_secs(set.repeat_minutes as u64 * 60)),
                _ => Repeat::Forever,
            },
            speed: set.speed as f64,
        };
        let name = entry.name.clone();
        let m = m.clone();
        if m.target.is_none() {
            win::give_focus_away();
        }
        self.hotkeys.with_held(&[1, 2], &m);
        let own_key = hotkeys::played(&self.settings.hotkeys, &[1, 2, 0, 3, 4], &m).filter(|i| !self.taken.contains(i));
        // Our own window must not hide what the macro looks for
        if m.watches() {
            screenshot::leave_out(win::hwnd() as isize, true);
        }
        self.run += 1;
        let run = self.run;
        let picture = self.wants_picture().then(|| (m.target.clone(), win::hwnd() as isize));
        let player = Player::start(m, options, move |end, p| {
            // Taken here, before our window grows back over the game
            let shot = picture.filter(|_| end == End::Finished).map(|(t, ours)| screenshot::take(t.as_ref(), ours));
            later(move |s| s.ended(run, end, p, shot))
        });
        self.job = Job::Playing { player, paused: false, name, told: (0, Duration::ZERO) };
        self.running(Mode::Playing);
        if let Some(i) = own_key {
            let key = self.settings.hotkeys[i].map(hotkeys::name).unwrap_or_default();
            self.fail(format!("This macro presses {key} itself, which is also the hotkey for {}. Change one of them.", HOTKEY_LABELS[i]));
        }
    }

    fn ended(&mut self, run: u64, end: End, mut p: Progress, shot: Option<std::io::Result<Screenshot>>) {
        if run != self.run || !matches!(self.job, Job::Playing { .. }) {
            return;
        }
        let Job::Playing { name, .. } = std::mem::replace(&mut self.job, Job::Idle) else { return };
        self.stopped();
        match end {
            End::Stopped => {}
            End::Finished => {
                // A time limit can end it during the first run
                p.loops = p.loops.max(1);
                let loops = text::count(p.loops as u64, "loop");
                // The compact bar stays small instead
                if !self.settings.compact {
                    self.say(format!("{name} finished: {loops} in {}", text::clock(p.elapsed)));
                }
                let message = Message { title: format!("Loop Finished #{}", text::number(p.loops as u64)), facts: total_time(p), ..Default::default() };
                self.tell_discord(message, || shot);
            }
            End::WindowMissing => {
                let title = self.open.as_ref().and_then(|(_, m)| m.target.as_ref()).map(|t| t.title.clone()).unwrap_or_default();
                self.fail(format!("The window \"{title}\" is not open. Open it, then play again."));
                self.stopped_early(p, "The macro's window was closed or minimized.");
            }
            End::NotSeen => {
                let why = "The color or picture the macro waited for did not show up.";
                self.fail(why);
                self.stopped_early(p, why);
            }
            End::Blocked => {
                self.fail("Windows blocked the input. If the game runs as administrator, start ReTrack as administrator too.");
                self.stopped_early(p, "Windows blocked the input.");
            }
        }
    }

    pub fn pause(&mut self) {
        let mode = match &mut self.job {
            Job::Playing { player, paused, .. } => {
                *paused = !*paused;
                player.set_paused(*paused);
                if *paused { Mode::Paused } else { Mode::Playing }
            }
            _ => return,
        };
        self.api().set_mode(mode);
    }

    pub fn toggle_clicker(&mut self) {
        match &self.job {
            Job::Clicking(c, _) => {
                c.stop();
                self.stopped();
            }
            Job::Idle if self.waiting.is_none() => {
                let set = &self.settings;
                let clicker = Clicker::start(ClickOptions {
                    interval: Duration::from_millis(set.click_ms as u64),
                    button: if set.click_right { Button::Right } else { Button::Left },
                    at: if set.click_fixed { set.click_at } else { None },
                });
                self.job = Job::Clicking(clicker, Instant::now());
                self.hotkeys.with_shift_and_ctrl(&[3]);
                self.running(Mode::Clicking);
            }
            _ => {}
        }
    }

    /// Not right after the start, then the user is still at the PC
    fn stopped_early(&self, p: Progress, why: &str) {
        if p.elapsed >= MESSAGE_GAP {
            let message = Message { title: "Stopped Early".into(), text: why.into(), facts: total_time(p), bad: true, picture: None };
            self.tell_discord(message, || None);
        }
    }

    fn wants_picture(&self) -> bool {
        self.settings.webhook_picture && !self.settings.webhook.is_empty()
    }

    fn tell_discord(&self, message: Message, shot: impl FnOnce() -> Option<std::io::Result<Screenshot>> + Send + 'static) {
        let url = self.settings.webhook.clone();
        if url.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            if let Err(e) = send(&url, message, shot()) {
                later(move |s| s.fail(format!("The Discord message was not sent: {e}")));
            }
        });
    }

    // ---- macro list ----

    /// Reads the folder again and keeps the open macro selected
    fn reload(&mut self) {
        self.list = self.library.list();
        let items: Vec<MacroItem> = self
            .list
            .iter()
            .map(|e| MacroItem {
                name: e.name.as_str().into(),
                length: text::length(e.duration).into(),
                steps: text::count(e.steps as u64, "step").into(),
            })
            .collect();
        let at = self.open.as_ref().and_then(|(o, _)| self.list.iter().position(|e| e.path == o.path));
        self.api().set_macros(ModelRc::new(VecModel::from(items)));
        self.api().set_selected(at.map_or(-1, |i| i as i32));
    }

    fn show_open(&mut self) {
        let api = self.api();
        match &self.open {
            Some((e, m)) => {
                api.set_has_macro(true);
                api.set_macro_name(e.name.as_str().into());
                api.set_macro_detail(format!("{}  ·  {}", text::length(m.duration()), text::count(m.steps.len() as u64, "step")).into());
                api.set_target_name(m.target.as_ref().map(|t| t.title.as_str()).unwrap_or_default().into());
                self.steps.show(m);
            }
            None => {
                api.set_has_macro(false);
                api.set_macro_name("".into());
                api.set_macro_detail("".into());
                api.set_target_name("".into());
                self.steps.show(&Macro::default());
            }
        }
        api.set_has_watch(self.open.as_ref().is_some_and(|(_, m)| m.watches()));
        api.set_can_undo(!self.undo.is_empty());
        api.set_can_redo(!self.redo.is_empty());
        self.count_selected();
    }

    fn open_macro(&mut self, e: Entry, m: Macro) {
        self.settings.last_macro = e.name.clone();
        self.open = Some((e, Arc::new(m)));
        self.undo.clear();
        self.redo.clear();
        self.show_open();
    }

    fn added(&mut self, e: Entry, m: Macro) {
        self.open_macro(e, m);
        self.reload();
        self.save_settings();
    }

    pub fn select(&mut self, i: usize) {
        if !self.idle() {
            return;
        }
        let Some(e) = self.list.get(i).cloned() else { return };
        match format::load(&e.path) {
            Ok(m) => {
                // Clicked again, so its Undo stays
                if !self.open.as_ref().is_some_and(|(o, now)| o.path == e.path && **now == m) {
                    self.open_macro(e, m);
                }
                self.api().set_selected(i as i32);
            }
            Err(err) => {
                self.fail(format!("Could not open {}: {err}", e.name));
                self.reload();
            }
        }
    }

    pub fn rename(&mut self, i: usize, name: &str) {
        let Some(e) = self.list.get(i).cloned() else { return };
        let name = name.trim();
        if !self.idle() || name == e.name {
            return;
        }
        match self.library.rename(&e, name) {
            Ok(new) => {
                if let Some((o, _)) = self.open.as_mut().filter(|(o, _)| o.path == e.path) {
                    self.settings.last_macro = new.name.clone();
                    *o = new.clone();
                    self.api().set_macro_name(new.name.as_str().into());
                }
                self.say("");
            }
            Err(err) => self.fail(err.to_string()),
        }
        self.reload();
    }

    pub fn delete(&mut self, i: usize) {
        let Some(e) = self.list.get(i).cloned() else { return };
        if !self.idle() {
            return;
        }
        if let Err(err) = self.library.delete(&e) {
            self.fail(format!("Could not delete {}: {err}", e.name));
            return;
        }
        let was_open = self.open.as_ref().is_some_and(|(o, _)| o.path == e.path);
        if was_open {
            self.open = None;
            self.undo.clear();
            self.redo.clear();
        }
        self.reload();
        if was_open {
            self.show_open();
            if !self.list.is_empty() {
                self.select(i.min(self.list.len() - 1));
            }
        }
        self.say(format!("Deleted {}.", e.name));
    }

    pub fn import(&mut self) {
        if !self.idle() {
            return;
        }
        let owner = win::hwnd() as isize;
        // The bar has no list, so there this is how a saved macro is opened
        let start = self.settings.compact.then(|| self.folder.clone());
        std::thread::spawn(move || {
            if let Some(path) = win::pick_file(owner, start) {
                later(move |s| s.import_file(&path));
            }
        });
    }

    fn import_file(&mut self, path: &Path) {
        if !self.idle() {
            return;
        }
        // Already in the list, so only open it. It may have been put there just now.
        self.reload();
        // The same file can be written in other ways, for example in small letters
        let real = std::fs::canonicalize(path).ok();
        if let Some(i) = self.list.iter().position(|e| e.path == path || real.is_some() && std::fs::canonicalize(&e.path).ok() == real) {
            self.select(i);
            return;
        }
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        match format::load(path).and_then(|m| Ok((self.library.add(&name, &m)?, m))) {
            Ok((e, m)) => {
                let text = format!("Imported {}.", e.name);
                self.added(e, m);
                self.say(text);
            }
            Err(e) => self.fail(format!("Could not import {name}: {e}")),
        }
    }

    pub fn open_folder(&self) {
        if let Err(e) = std::process::Command::new("explorer").arg(&self.folder).spawn() {
            self.fail(format!("Could not open the folder: {e}"));
        }
    }

    // ---- editor ----

    pub fn row_clicked(&mut self, i: usize, shift: bool, ctrl: bool) {
        self.steps.click(i, shift, ctrl);
        self.count_selected();
    }

    pub fn select_all(&mut self) {
        self.steps.select_all();
        self.count_selected();
    }

    fn count_selected(&self) {
        let api = self.api();
        api.set_selected_rows(self.steps.selected().len() as i32);
        let watch = self.steps.watch();
        api.set_watch_selected(watch.is_some());
        api.set_picture_selected(watch.is_some_and(|w| matches!(w.look, Look::Picture(_))));
        if let Some(w) = watch {
            api.set_give_up(w.limit as i32);
            api.set_go_on(w.go_on);
        }
    }

    /// Changes the open macro, saves it, and makes it undoable
    fn change(&mut self, f: impl FnOnce(&mut Macro)) {
        if !matches!(self.job, Job::Idle) {
            return;
        }
        let Some((_, m)) = &self.open else { return };
        let old = m.clone();
        let mut new = Macro::clone(&old);
        f(&mut new);
        if new == *old {
            return;
        }
        if self.put(Arc::new(new)) {
            self.undo.push(old);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
            self.redo.clear();
            self.show_open();
        }
    }

    /// Saves first, so what is on screen is always what is in the file
    fn put(&mut self, m: Arc<Macro>) -> bool {
        let Some((e, open)) = &mut self.open else { return false };
        if let Err(err) = format::save(&e.path, &m) {
            self.fail(format!("Could not save the change: {err}"));
            return false;
        }
        *open = m;
        self.reload();
        true
    }

    pub fn delete_rows(&mut self) {
        let rows = self.steps.selected();
        self.change(|m| edit::delete(m, &rows));
    }

    pub fn set_wait(&mut self, ms: i32) {
        let rows = self.steps.selected();
        self.change(|m| edit::set_wait(m, &rows, ms.max(0) as u64 * 1000));
        if let Some(r) = rows.first() {
            self.steps.select_step(r.steps.start);
            self.count_selected();
        }
    }

    pub fn set_give_up(&mut self, seconds: i32) {
        self.change_watches(|w| w.limit = seconds.clamp(1, 86_400) as u32);
    }

    pub fn set_go_on(&mut self, on: bool) {
        self.change_watches(|w| w.go_on = on);
    }

    fn change_watches(&mut self, f: impl Fn(&mut Watch)) {
        let (rows, selected) = (self.steps.selected(), self.steps.selection());
        self.change(|m| edit::change_watches(m, &rows, f));
        self.steps.select(selected);
        self.count_selected();
    }

    pub fn step_back(&mut self, redo: bool) {
        if !self.idle() {
            return;
        }
        let from = if redo { &mut self.redo } else { &mut self.undo };
        let (Some(m), Some((_, now))) = (from.pop(), &self.open) else { return };
        let now = now.clone();
        if self.put(m.clone()) {
            if redo { self.undo.push(now) } else { self.redo.push(now) }
            self.show_open();
        } else if redo {
            self.redo.push(m);
        } else {
            self.undo.push(m);
        }
    }

    /// New steps go after the selected lines, or at the end. Selects the line of the step this far into them.
    fn insert(&mut self, select: usize, f: impl FnOnce(&mut Macro, usize)) {
        let Some((_, m)) = &self.open else { return };
        let at = self.steps.selected().last().map_or(m.steps.len(), |r| r.steps.end);
        self.change(|m| f(m, at));
        self.steps.select_step(at + select);
        self.count_selected();
    }

    // ---- waiting for a key, click or pick ----

    /// Starts waiting, or cancels when it already waits for the same thing
    fn wait_for(&mut self, what: Waiting) {
        let same = self.waiting.take().is_some_and(|(w, _)| w == what);
        if !same && matches!(self.job, Job::Idle) {
            let capture: Box<dyn Any> = match what {
                Waiting::Hotkey(_) | Waiting::AddKey => Box::new(Capture::key(move |k| later(move |s| s.got_key(what, k)))),
                Waiting::Spot | Waiting::AddClick => Box::new(Capture::click(move |p| later(move |s| s.got_click(what, p)))),
                _ => {
                    let target = self.open.as_ref().and_then(|(_, m)| m.target.clone());
                    let done = move |p| later(move |s| s.got_pick(what, p));
                    let pick = if what == Waiting::AddPicture { Pick::Picture } else { Pick::Color };
                    Box::new(Picker::start(pick, target, win::hwnd() as isize, done))
                }
            };
            self.waiting = Some((what, capture));
        }
        self.show_waiting();
    }

    fn show_waiting(&self) {
        let what = self.waiting.as_ref().map(|(w, _)| *w);
        self.api().set_picking(what == Some(Waiting::Spot));
        self.api().set_adding(match what {
            Some(Waiting::AddClick) => 1,
            Some(Waiting::AddKey) => 2,
            Some(Waiting::AddColor) => 3,
            Some(Waiting::AddPicture) => 4,
            _ => 0,
        });
        self.show_hotkeys();
    }

    /// Whatever the last view asked for is not wanted anymore
    pub fn view_changed(&mut self) {
        if self.cut.is_none() && self.waiting.as_ref().is_some_and(|(what, _)| *what != Waiting::WhileRecording) {
            self.waiting = None;
            self.show_waiting();
        }
        self.read_typed();
    }

    /// Now and then, for what Windows does not tell: another screen, or the user went to another program
    pub fn look_around(&mut self) {
        self.measure_screen();
        if matches!(self.waiting, Some((Waiting::Hotkey(_) | Waiting::AddKey, _))) && win::left() {
            self.view_changed();
        }
    }

    fn done_waiting(&mut self, what: Waiting) -> bool {
        let ours = self.waiting.as_ref().is_some_and(|(w, _)| *w == what);
        if ours {
            self.waiting = None;
            self.show_waiting();
        }
        ours
    }

    fn got_key(&mut self, what: Waiting, key: Option<(engine::model::Hotkey, engine::model::Key)>) {
        if !self.done_waiting(what) {
            return;
        }
        let Some((hotkey, key)) = key else { return };
        match what {
            Waiting::Hotkey(i) => {
                // Shift, Ctrl, Alt and the Windows keys only work together with another key
                if matches!(hotkey.vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
                    self.fail("A hotkey needs a normal key too, for example Ctrl+F6.");
                    return;
                }
                if let Some(other) = (0..HOTKEYS).find(|&o| o != i && self.settings.hotkeys[o] == Some(hotkey)) {
                    self.fail(format!("{} is already used for {}.", hotkeys::name(hotkey), HOTKEY_LABELS[other]));
                    return;
                }
                self.settings.hotkeys[i] = Some(hotkey);
                self.save_settings();
                self.set_hotkeys();
            }
            _ => {
                // It would stop or pause the macro, and games do not get to see a hotkey
                let plain = engine::model::Hotkey { vk: key.vk, ctrl: false, alt: false, shift: false };
                if let Some(i) = (0..HOTKEYS).find(|&i| self.settings.hotkeys[i] == Some(plain)) {
                    self.fail(format!("{} is the hotkey for {}, so a macro cannot use it. Change the hotkey first.", hotkeys::name(plain), HOTKEY_LABELS[i]));
                    return;
                }
                self.insert(1, |m, at| edit::insert_key(m, at, key))
            }
        }
    }

    fn got_click(&mut self, what: Waiting, spot: Option<(i32, i32)>) {
        if !self.done_waiting(what) {
            return;
        }
        let Some((x, y)) = spot else { return };
        if what == Waiting::Spot {
            self.settings.click_at = Some((x, y));
            self.api().set_click_x(x);
            self.api().set_click_y(y);
            self.save_settings();
            return;
        }
        let Some((_, m)) = &self.open else { return };
        let Some((x, y)) = m.target.as_ref().map_or(Some((x, y)), |t| target::recorded(t, x, y)) else {
            self.fail("Open the macro's window first, so the click lands in the right place.");
            return;
        };
        self.insert(1, |m, at| edit::insert_click(m, at, x, y, Button::Left));
    }

    fn got_pick(&mut self, what: Waiting, picked: std::io::Result<Option<Picked>>) {
        if !self.done_waiting(what) {
            return;
        }
        let picked = picked.unwrap_or_else(|e| {
            self.fail(e.to_string());
            None
        });
        match picked {
            Some(Picked::Picture { x, y, picture }) => {
                self.cut_at = (x, y);
                self.cut_out(what, picture);
            }
            picked => self.add_pick(picked),
        }
    }

    /// Puts it in the macro. None goes on without one.
    fn add_pick(&mut self, picked: Option<Picked>) {
        if let Job::Recording(r, _) = &self.job {
            if picked.is_some() {
                // So a second picture gets the message again
                self.hint.0 = NOTHING;
            }
            return r.resume(picked);
        }
        match picked {
            Some(Picked::Color { x, y, rgb }) => self.insert(0, |m, at| edit::insert_color(m, at, x, y, rgb)),
            Some(Picked::Picture { picture, .. }) => self.insert(0, |m, at| edit::insert_picture(m, at, picture)),
            None => {}
        }
    }

    // ---- picture editor ----

    /// Opens the picture editor. Until it is closed everything else waits.
    fn cut_out(&mut self, what: Waiting, picture: Picture) {
        self.waiting = Some((what, Box::new(())));
        self.api().set_cut_like(picture.like as i32);
        self.api().set_cut_click(picture.click);
        self.cut = Some(Cutout::new(picture));
        self.api().set_strip(false);
        self.api().set_view(View::Picture);
        self.show_cut();
        if let Job::Recording(..) = self.job {
            // Escape and Enter are for the editor now
            win::no_focus(false);
            win::to_front(win::hwnd() as isize);
        }
    }

    fn show_cut(&self) {
        let Some(cut) = &self.cut else { return };
        let (width, height) = cut.picture.shot.size();
        // A trace of the removed parts stays, to see what can be brought back
        let mut shown = cut.picture.rgba();
        shown.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = (*alpha).max(40));
        self.api().set_cut_image(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&shown, width as u32, height as u32)));
        self.api().set_cut_can_undo(cut.can_undo());
        self.api().set_cut_problem("".into());
    }

    /// Runs one of the tools
    pub fn cut(&mut self, f: impl FnOnce(&mut Cutout)) {
        if let Some(cut) = &mut self.cut {
            f(cut);
            self.show_cut();
        }
    }

    pub fn cut_reach(&self) -> u8 {
        self.api().get_cut_reach().clamp(1, 100) as u8
    }

    pub fn close_cut(&mut self, done: bool) {
        let Some(cut) = &self.cut else { return };
        if done && Finder::new(&cut.picture).is_none() {
            self.api().set_cut_problem("What is left is almost one color. Bring back some of what is around it.".into());
            return;
        }
        let (like, click) = (self.api().get_cut_like().clamp(1, 100) as u8, self.api().get_cut_click());
        let picture = self.cut.take().map(|c| Picture { like, click, ..c.picture }).filter(|_| done);
        let what = self.waiting.take().map(|(what, _)| what);
        self.show_waiting();
        if let Job::Recording(..) = self.job {
            self.api().set_view(View::Main);
            self.api().set_strip(self.settings.strip && !self.settings.compact);
            win::to_front(self.game);
            win::no_focus(true);
            // The window toolkit sets the style again a moment later, when it is no longer on top
            Timer::single_shot(Duration::from_millis(200), || {
                with(|s| {
                    if !matches!(s.job, Job::Idle) && s.cut.is_none() {
                        win::no_focus(true);
                    }
                })
            });
        } else {
            self.api().set_view(View::Editor);
        }
        if let Some(Waiting::EditPicture(i)) = what {
            let selected = self.steps.selection();
            self.change(|m| {
                if let (Some(old), Some(new)) = (m.pictures.get_mut(i), picture) {
                    *old = Arc::new(new);
                }
            });
            self.steps.select(selected);
            self.count_selected();
        } else {
            let (x, y) = self.cut_at;
            self.add_pick(picture.map(|picture| Picked::Picture { x, y, picture }));
        }
    }

    pub fn edit_picture(&mut self) {
        let (Some((_, m)), Some(Watch { look: Look::Picture(i), .. }), true) = (&self.open, self.steps.watch(), self.idle()) else { return };
        if let Some(picture) = m.pictures.get(i) {
            let picture = Picture::clone(picture);
            self.cut_out(Waiting::EditPicture(i), picture);
        }
    }

    pub fn add_watch(&mut self, picture: bool) {
        self.wait_for(if picture { Waiting::AddPicture } else { Waiting::AddColor });
    }

    pub fn add_click(&mut self) {
        self.wait_for(Waiting::AddClick);
    }

    pub fn add_key(&mut self) {
        self.wait_for(Waiting::AddKey);
    }

    pub fn pick_spot(&mut self) {
        self.wait_for(Waiting::Spot);
    }

    pub fn change_hotkey(&mut self, i: usize) {
        if i < HOTKEYS {
            self.wait_for(Waiting::Hotkey(i));
        }
    }

    // ---- settings ----

    fn set_hotkeys(&mut self) {
        self.taken = self.hotkeys.set(&self.settings.hotkeys);
        self.show_hotkeys();
    }

    fn show_hotkeys(&self) {
        let listening = match &self.waiting {
            Some((Waiting::Hotkey(i), _)) => Some(*i),
            _ => None,
        };
        let rows: Vec<HotkeyRow> = (0..HOTKEYS)
            .map(|i| HotkeyRow {
                label: HOTKEY_LABELS[i].into(),
                key: self.settings.hotkeys[i].map(hotkeys::name).unwrap_or_default().into(),
                listening: listening == Some(i),
                taken: self.taken.contains(&i),
            })
            .collect();
        self.api().set_hotkeys(ModelRc::new(VecModel::from(rows)));
    }

    pub fn reset_hotkeys(&mut self) {
        self.waiting = None;
        self.settings.hotkeys = Settings::default().hotkeys;
        self.save_settings();
        self.set_hotkeys();
        self.show_waiting();
    }

    fn show_settings(&self) {
        let (api, s) = (self.api(), &self.settings);
        api.set_version(env!("CARGO_PKG_VERSION").into());
        api.set_repeat(s.repeat);
        api.set_repeat_times(s.repeat_times);
        api.set_repeat_minutes(s.repeat_minutes);
        api.set_speed(s.speed);
        api.set_follow_window(s.follow_window);
        api.set_click_ms(s.click_ms);
        api.set_click_right(s.click_right);
        api.set_click_fixed(s.click_fixed);
        let (x, y) = s.click_at.unwrap_or_default();
        api.set_click_x(x);
        api.set_click_y(y);
        api.set_strip_while_running(s.strip);
        api.set_on_top(s.on_top);
        api.set_compact(s.compact);
        api.set_webhook(s.webhook.as_str().into());
        api.set_webhook_picture(s.webhook_picture);
        api.set_webhook_when(s.webhook_when);
        api.set_webhook_minutes(s.webhook_minutes);
    }

    /// The webhook field does not say that it was changed if it disappears while it is used
    fn read_typed(&mut self) {
        if self.api().get_webhook().trim() != self.settings.webhook {
            self.read_settings();
        }
    }

    /// The window must not be higher than its screen
    pub fn measure_screen(&self) {
        if let Some(room) = win::room() {
            self.api().set_room(room as f32 / self.app.window().scale_factor());
        }
    }

    /// Something in the window was changed
    pub fn read_settings(&mut self) {
        let api = self.app.global::<Api>();
        let s = &mut self.settings;
        s.repeat = api.get_repeat().clamp(0, 3);
        s.repeat_times = api.get_repeat_times().clamp(1, 100_000);
        s.repeat_minutes = api.get_repeat_minutes().clamp(1, 10_080);
        s.speed = api.get_speed().clamp(0.1, 10.0);
        s.follow_window = api.get_follow_window();
        s.click_ms = api.get_click_ms().clamp(1, 3_600_000);
        s.click_right = api.get_click_right();
        s.click_fixed = api.get_click_fixed();
        s.click_at = Some((api.get_click_x(), api.get_click_y()));
        s.strip = api.get_strip_while_running();
        s.on_top = api.get_on_top();
        s.compact = api.get_compact();
        s.webhook_picture = api.get_webhook_picture();
        s.webhook_when = api.get_webhook_when().clamp(0, 2);
        s.webhook_minutes = api.get_webhook_minutes().clamp(1, 1440);
        let url = api.get_webhook().trim().to_string();
        let ok = url.is_empty() || webhook::valid(&url);
        let kept = if s.webhook.is_empty() { "" } else { " The last one is still used." };
        api.set_webhook_state(if ok { String::new() } else { format!("Not a Discord webhook address. Copy the webhook URL from your Discord channel settings.{kept}") }.into());
        if ok {
            s.webhook = url;
        }
        self.save_settings();
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.save(&self.settings_file) {
            self.fail(format!("Could not save the settings: {e}"));
        }
    }

    pub fn test_webhook(&mut self) {
        self.read_settings();
        let url = self.settings.webhook.clone();
        // Not the last one if something else is typed now
        if url.is_empty() || self.api().get_webhook().trim() != url {
            return;
        }
        self.api().set_webhook_state("Sending".into());
        let picture = self.wants_picture().then(|| win::hwnd() as isize);
        std::thread::spawn(move || {
            let shot = picture.map(|ours| screenshot::take(None, ours));
            let message = Message {
                title: "Test Message".into(),
                text: "News about your macros will look like this.".into(),
                ..Default::default()
            };
            let state = match send(&url, message, shot) {
                Ok(()) => "Sent".to_string(),
                Err(e) => e.to_string(),
            };
            later(move |s| s.api().set_webhook_state(state.into()));
        });
    }
}

fn total_time(p: Progress) -> Vec<(&'static str, String)> {
    vec![("Total time", text::length(p.elapsed.as_micros() as u64))]
}

/// The message still goes out when there is no picture, and says why
fn send(url: &str, mut message: Message, shot: Option<std::io::Result<Screenshot>>) -> std::io::Result<()> {
    match shot.map(|s| s.and_then(Screenshot::png)).transpose() {
        Ok(picture) => message.picture = picture,
        Err(e) => message.text += &format!("\nNo screenshot: {e}"),
    }
    webhook::send(url, &message)
}

/// Discord turns this into "in 11 minutes" and keeps it up to date
fn countdown(what: &str, left: Duration) -> String {
    let Some(at) = std::time::SystemTime::now().checked_add(left) else { return String::new() };
    let at = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("{what} <t:{at}:R>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::model::{Action, Hotkey, Key, Step};
    use slint::platform::{Platform, WindowAdapter, software_renderer::{MinimalSoftwareWindow, RepaintBufferType}};

    struct Hidden(Rc<MinimalSoftwareWindow>);
    impl Platform for Hidden {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// Everything but the window and the hotkeys, in an empty temporary folder
    fn state(name: &str) -> (State, PathBuf) {
        let _ = slint::platform::set_platform(Box::new(Hidden(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))));
        let folder = std::env::temp_dir().join(format!("retrack-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let macros = folder.join("macros");
        let library = Library::open(&macros).unwrap();
        let s = State {
            app: App::new().unwrap(), settings: Settings::default(), settings_file: folder.join("settings.json"), folder: macros, library,
            steps: Rc::new(Steps::default()), hotkeys: Hotkeys::start(|_| {}),
            list: vec![], open: None, undo: vec![], redo: vec![], job: Job::Idle, run: 0, waiting: None, cut: None, cut_at: (0, 0),
            hint: (NOTHING, Instant::now()), game: 0, taken: vec![], timer: Timer::default(),
        };
        s.show_settings();
        (s, folder)
    }

    fn click(down: bool) -> Step {
        Step { wait: 1, action: Action::Button { button: Button::Left, down } }
    }
    fn add(s: &mut State, name: &str) -> Entry {
        let m = Macro { steps: vec![click(true), click(false)], ..Default::default() };
        let e = s.library.add(name, &m).unwrap();
        s.added(e.clone(), m);
        e
    }

    #[test]
    fn leaving_a_view_stops_waiting_and_keeps_the_webhook() {
        let (mut s, folder) = state("leave");
        s.waiting = Some((Waiting::AddKey, Box::new(())));
        s.api().set_webhook("https://discord.com/api/webhooks/1/abc".into());
        s.view_changed();
        assert!(s.idle());
        assert_eq!(Settings::load(&folder.join("settings.json")).unwrap().webhook, "https://discord.com/api/webhooks/1/abc");
        // A picture that is being cut out needs its Done or Cancel
        s.waiting = Some((Waiting::AddPicture, Box::new(())));
        s.cut = Some(Cutout::new(Screenshot::new(1, 1, vec![0; 3]).into()));
        s.view_changed();
        assert!(!s.idle());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_wrong_webhook_keeps_the_last_one() {
        let (mut s, folder) = state("webhook");
        let saved = || Settings::load(&folder.join("settings.json")).unwrap().webhook;
        for (typed, kept) in [("https://discord.com/api/webhooks/1/abc", "https://discord.com/api/webhooks/1/abc"), ("x", "https://discord.com/api/webhooks/1/abc"), ("", "")] {
            s.api().set_webhook(typed.into());
            s.view_changed();
            assert_eq!(saved(), kept);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn clicking_the_open_macro_keeps_its_undo() {
        let (mut s, folder) = state("undo");
        let e = add(&mut s, "Farm");
        s.waiting = Some((Waiting::AddKey, Box::new(())));
        s.got_key(Waiting::AddKey, Some((Hotkey { vk: 0x57, ctrl: false, alt: false, shift: false }, Key { scan: 17, extended: false, vk: 0x57 })));
        s.select(0);
        assert_eq!(s.undo.len(), 1);
        // Changed by another program
        format::save(&e.path, &Macro { steps: vec![click(true)], ..Default::default() }).unwrap();
        s.select(0);
        assert_eq!((s.undo.len(), s.open.as_ref().unwrap().1.steps.len()), (0, 1));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn its_own_hotkeys_cannot_be_steps() {
        let (mut s, folder) = state("own");
        add(&mut s, "Farm");
        for (vk, steps) in [(0x71, 2), (0x72, 2), (0x77, 2), (0x57, 4)] {
            s.waiting = Some((Waiting::AddKey, Box::new(())));
            s.got_key(Waiting::AddKey, Some((Hotkey { vk, ctrl: false, alt: false, shift: false }, Key { scan: 17, extended: false, vk })));
            assert_eq!(s.open.as_ref().unwrap().1.steps.len(), steps);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_same_file_is_not_imported_twice() {
        let (mut s, folder) = state("same");
        let e = add(&mut s, "Farm");
        s.import_file(&PathBuf::from(e.path.to_string_lossy().to_uppercase()));
        assert_eq!(s.list.len(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
