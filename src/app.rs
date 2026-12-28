//! Joins the window and the engine.
use crate::{steps::Steps, text, win};
use engine::capture::Capture;
use engine::clicker::{ClickOptions, Clicker};
use engine::hotkeys::{self, Hotkeys};
use engine::library::{Entry, Library};
use engine::model::{Action, Button, Macro};
use engine::play::{End, PlayOptions, Player, Progress, Repeat};
use engine::record::{RecordOptions, Recorder};
use engine::settings::Settings;
use engine::screenshot::{self, Screenshot};
use engine::webhook::{self, Message};
use engine::{edit, format, target};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ui::{Api, App, HotkeyRow, MacroItem, Mode, View};

const UNDO_LIMIT: usize = 100;
/// Shortest time between Discord messages. It refuses more than about 30 a minute.
const MESSAGE_GAP: Duration = Duration::from_secs(10);
const HOTKEY_LABELS: [&str; 4] = ["Record", "Play or stop", "Pause", "Auto clicker"];

enum Job {
    Idle,
    Recording(Recorder, Instant),
    /// told: runs and playing time at the last Discord update
    Playing { player: Player, paused: bool, name: String, told: (u32, Duration) },
    Clicking(Clicker, Instant),
}

/// What a waiting capture is for
#[derive(Clone, Copy, PartialEq)]
enum Waiting {
    Hotkey(usize),
    Spot,
    AddClick,
    AddKey,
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
    waiting: Option<(Waiting, Capture)>,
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
            0 => s.record(false),
            1 => s.play(),
            2 => s.pause(),
            _ => s.toggle_clicker(),
        })
    });
    let steps = Rc::new(Steps::default());
    app.global::<Api>().set_rows(ModelRc::from(steps.clone()));
    let mut s = State {
        app, settings, settings_file, folder: macros, library, steps, hotkeys,
        list: vec![], open: None, undo: vec![], redo: vec![], job: Job::Idle, run: 0,
        waiting: None, taken: vec![], timer: Timer::default(),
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
        match std::mem::replace(&mut s.job, Job::Idle) {
            // A recording is worth keeping
            Job::Recording(r, _) => s.keep(r.stop()),
            Job::Playing { player, .. } => player.stop(),
            Job::Clicking(c, _) => c.stop(),
            Job::Idle => {}
        }
        let at = s.app.window().position();
        s.settings.window = Some((at.x, at.y));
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
    }

    /// Sends a Discord update when it is time for one
    fn update_discord(&mut self) {
        let set = &self.settings;
        let every_run = set.webhook_when == 1;
        let gap = if every_run { MESSAGE_GAP } else { Duration::from_secs(set.webhook_minutes as u64 * 60) };
        let Job::Playing { player, told, .. } = &mut self.job else { return };
        let p = player.progress();
        // After the last run the finished message comes instead
        let last = set.repeat == 1 && p.loops >= set.repeat_times as u32;
        if set.webhook_when == 0 || last || p.elapsed < told.1 + gap || (every_run && p.loops == told.0) {
            return;
        }
        *told = (p.loops, p.elapsed);
        let run = self.run_length();
        let left = match set.repeat {
            1 => ("Ends", run.saturating_mul(set.repeat_times as u32).saturating_sub(p.elapsed)),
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
            Job::Recording(r, since) => (since.elapsed(), text::count(r.count() as u64, "step"), 0.0),
            Job::Clicking(c, since) => (since.elapsed(), text::count(c.count(), "click"), 0.0),
            Job::Playing { player, .. } => {
                let p = player.progress();
                let run = text::number(p.loops as u64 + 1);
                let count = match self.settings.repeat {
                    0 => String::new(),
                    1 => format!("Loop {} of {}", text::number((p.loops as u64 + 1).min(self.settings.repeat_times as u64)), text::number(self.settings.repeat_times as u64)),
                    _ => format!("Loop {run}"),
                };
                (p.elapsed, count, p.position)
            }
        };
        api.set_time(text::clock(time).into());
        api.set_count(count.into());
        api.set_progress(progress);
    }

    /// by_button: stopped with a click on our own window, which must not end up in the macro
    pub fn record(&mut self, by_button: bool) {
        if self.waiting.is_some() {
            return;
        }
        match std::mem::replace(&mut self.job, Job::Idle) {
            Job::Recording(r, _) => {
                let mut m = r.stop();
                self.stopped();
                if by_button {
                    drop_last_click(&mut m);
                }
                self.keep(m);
            }
            Job::Idle => {
                let options = RecordOptions {
                    follow_window: self.settings.follow_window,
                    ignore: self.settings.hotkeys.iter().flatten().copied().collect(),
                };
                match Recorder::start(options) {
                    Ok(r) => {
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
        api.set_selected_rows(0);
        api.set_can_undo(!self.undo.is_empty());
        api.set_can_redo(!self.redo.is_empty());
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
                self.open_macro(e, m);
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
        if let Some(i) = self.list.iter().position(|e| e.path == path) {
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
        self.api().set_selected_rows(self.steps.selected().len() as i32);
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

    /// New steps go after the selected lines, or at the end
    fn insert(&mut self, f: impl FnOnce(&mut Macro, usize)) {
        let Some((_, m)) = &self.open else { return };
        let at = self.steps.selected().last().map_or(m.steps.len(), |r| r.steps.end);
        self.change(|m| f(m, at));
        self.steps.select_step(at + 1);
        self.count_selected();
    }

    // ---- waiting for a key or click ----

    /// Starts waiting, or cancels when it already waits for the same thing
    fn wait_for(&mut self, what: Waiting) {
        let same = self.waiting.take().is_some_and(|(w, _)| w == what);
        if !same && matches!(self.job, Job::Idle) {
            let capture = match what {
                Waiting::Hotkey(_) | Waiting::AddKey => Capture::key(move |k| later(move |s| s.got_key(what, k))),
                Waiting::Spot | Waiting::AddClick => Capture::click(move |p| later(move |s| s.got_click(what, p))),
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
            _ => 0,
        });
        self.show_hotkeys();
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
                if let Some(other) = (0..4).find(|&o| o != i && self.settings.hotkeys[o] == Some(hotkey)) {
                    self.fail(format!("{} is already used for {}.", hotkeys::name(hotkey), HOTKEY_LABELS[other]));
                    return;
                }
                self.settings.hotkeys[i] = Some(hotkey);
                self.save_settings();
                self.set_hotkeys();
            }
            _ => self.insert(|m, at| edit::insert_key(m, at, key)),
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
        let (ox, oy) = match m.target.as_ref().map(target::origin) {
            None => (0, 0),
            Some(Some(corner)) => corner,
            Some(None) => {
                self.fail("Open the macro's window first, so the click lands in the right place.");
                return;
            }
        };
        self.insert(|m, at| edit::insert_click(m, at, x - ox, y - oy, Button::Left));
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
        if i < 4 {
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
        let rows: Vec<HotkeyRow> = (0..4)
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
        api.set_webhook_state(if ok { "" } else { "Not a Discord webhook address. Copy the webhook URL from your Discord channel settings." }.into());
        s.webhook = if ok { url } else { String::new() };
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
        if url.is_empty() {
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

/// Removes everything from the last left press on: that was the click on our stop button
fn drop_last_click(m: &mut Macro) {
    let press = |s: &engine::model::Step| matches!(s.action, Action::Button { button: Button::Left, down: true });
    if let Some(at) = m.steps.iter().rposition(press) {
        m.steps.truncate(at);
    }
}

#[test]
fn stop_click_is_dropped() {
    use engine::model::Step;
    let click = |down| Step { wait: 1, action: Action::Button { button: Button::Left, down } };
    let mut m = Macro { steps: vec![click(true), click(false), click(true), click(false)], target: None };
    drop_last_click(&mut m);
    assert_eq!(m.steps, [click(true), click(false)]);
}
