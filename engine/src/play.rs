use crate::{
    look::{Finder, same_color},
    model::{Action, Button, Look, Macro, Watch},
    screenshot,
    target::{recorded_at, win},
};
use std::{
    cell::OnceCell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsWindow};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Repeat { Once, Times(u32), For(Duration), Forever }

#[derive(Clone, Copy, Debug)]
pub struct PlayOptions { pub repeat: Repeat, pub speed: f64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Finished,
    Stopped,
    /// The macro's window is not open
    WindowMissing,
    /// Windows refused the input, for example because the game runs as administrator
    Blocked,
    /// What a step waited for did not show up in time
    NotSeen,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    /// Full runs done
    pub loops: u32,
    /// Position in the current run, 0 to 1
    pub position: f32,
    /// Time played, without pauses
    pub elapsed: Duration,
    /// Waits for something on the screen
    pub waiting: bool,
}

/// How often to look where the window is
const LOOK: Duration = Duration::from_millis(100);
/// Shortest time between two looks at the screen
const GLANCE: Duration = Duration::from_millis(50);
/// Further behind than this means the PC slept or froze
const STALL: Duration = Duration::from_millis(250);

pub struct Player(Arc<Shared>);

struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    wake: win::Event,
    /// Set once nothing more will be sent
    idle: win::Event,
    clock: Mutex<Clock>,
    /// One run at the chosen speed
    length: Duration,
}

struct Clock {
    start: Instant,
    /// Set while the clock stands still
    frozen: Option<Instant>,
    /// When the current run began
    run: Duration,
    loops: u32,
    /// Since when it waits for something on the screen
    waiting: Option<Duration>,
}

impl Clock {
    fn played(&self) -> Duration {
        self.frozen.unwrap_or_else(Instant::now).saturating_duration_since(self.start)
    }
    fn freeze(&mut self) {
        self.frozen = Some(self.frozen.unwrap_or_else(Instant::now));
    }
    fn resume(&mut self) {
        if let Some(since) = self.frozen.take() {
            self.start += since.elapsed();
        }
    }
}

impl Player {
    /// on_end runs once, on the player's own thread
    pub fn start(m: Arc<Macro>, o: PlayOptions, on_end: impl FnOnce(End, Progress) + Send + 'static) -> Player {
        let speed = if o.speed.is_finite() && o.speed > 0.0 { o.speed } else { 1.0 };
        let now = Instant::now();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            wake: win::Event::new(false),
            idle: win::Event::new(true),
            clock: Mutex::new(Clock { start: now, frozen: Some(now), run: Duration::ZERO, loops: 0, waiting: None }),
            length: scale(m.duration(), speed),
        });
        let player = Player(shared.clone());
        thread::spawn(move || {
            let _pixels = win::real_pixels();
            win::top_priority();
            let limit = if let Repeat::For(time) = o.repeat { time } else { Duration::MAX };
            let mut run = Run {
                m: &m,
                shared: &shared,
                speed,
                limit,
                sleeper: win::Sleeper::new(),
                window: None,
                held: Vec::new(),
                nowhere: Nowhere::default(),
                cursor: None,
                pictures: m.pictures.iter().map(|_| OnceCell::new()).collect(),
            };
            let end = run.play(o.repeat).err().unwrap_or(End::Finished);
            run.release();
            shared.clock.lock().unwrap().freeze();
            shared.idle.set();
            on_end(end, shared.progress());
        });
        player
    }
    pub fn set_paused(&self, paused: bool) {
        self.0.paused.store(paused, SeqCst);
        self.0.wake.set();
    }
    /// Returns once no more input will be sent and every held key is released
    pub fn stop(&self) {
        self.0.stop.store(true, SeqCst);
        self.0.wake.set();
        self.0.idle.wait();
    }
    pub fn progress(&self) -> Progress {
        self.0.progress()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn progress(&self) -> Progress {
        let clock = self.clock.lock().unwrap();
        let elapsed = clock.played();
        let run = clock.waiting.unwrap_or(elapsed).saturating_sub(clock.run).as_secs_f32();
        let position = (run / self.length.as_secs_f32().max(1e-6)).min(1.0);
        Progress { loops: clock.loops, position, elapsed, waiting: clock.waiting.is_some() }
    }
}

/// Recorded microseconds to playing time
fn scale(micros: u64, speed: f64) -> Duration {
    Duration::from_micros((micros as f64 / speed) as u64)
}

/// When the next run starts. Very short macros get a rest so they cannot fill the CPU.
fn next_run(run: Duration, length: Duration, now: Duration) -> Duration {
    if length < Duration::from_millis(1) { now + Duration::from_millis(1) } else { run + length }
}

/// Recorded position to screen position
fn to_screen(x: i32, y: i32, recorded: (i32, i32), place: win::Place) -> (i32, i32) {
    let axis = |v: i32, start: i32, was: i32, is: i32| {
        if was <= 0 || was == is { start.saturating_add(v) } else { start + (v as f64 * is as f64 / was as f64).round() as i32 }
    };
    (axis(x, place.x, recorded.0, place.width), axis(y, place.y, recorded.1, place.height))
}

/// Keeps the list of what is down, as the steps that pressed it
fn track(held: &mut Vec<Action>, action: Action) {
    let (pressed, down) = match action {
        Action::Key { key, down } => (Action::Key { key, down: true }, down),
        Action::Button { button, down } => (Action::Button { button, down: true }, down),
        _ => return,
    };
    held.retain(|h| *h != pressed);
    if down {
        held.push(pressed);
    }
}

fn released(pressed: Action) -> Action {
    match pressed {
        Action::Key { key, .. } => Action::Key { key, down: false },
        Action::Button { button, .. } => Action::Button { button, down: false },
        other => other,
    }
}

struct Window {
    hwnd: HWND,
    place: win::Place,
    /// None means look again before the next step
    looked: Option<Instant>,
}

/// Clicks at a place that is on no screen are left out, because Windows would do them at the nearest edge
#[derive(Default)]
struct Nowhere {
    now: bool,
    /// Their release is left out too
    pressed: Vec<Button>,
}

impl Nowhere {
    fn leaves_out(&mut self, action: Action) -> bool {
        match action {
            Action::Button { button, down } => {
                let before = self.pressed.len();
                self.pressed.retain(|b| *b != button);
                if down && self.now {
                    self.pressed.push(button);
                }
                if down { self.now } else { self.pressed.len() < before }
            }
            Action::Wheel { .. } => self.now,
            // Goes on from the edge, unless it turns the camera with a press that was left out
            Action::MoveBy { dx, dy } if (dx, dy) != (0, 0) && self.pressed.is_empty() => {
                self.now = false;
                false
            }
            _ => false,
        }
    }
}

struct Run<'a> {
    m: &'a Macro,
    shared: &'a Shared,
    speed: f64,
    limit: Duration,
    sleeper: win::Sleeper,
    window: Option<Window>,
    held: Vec<Action>,
    nowhere: Nowhere,
    /// Last Move, to put the cursor back after a pause
    cursor: Option<Action>,
    /// Made at the first look, because that takes long for a large one. None for a plain one, which cannot be found.
    pictures: Vec<OnceCell<Option<Finder>>>,
}

impl Run<'_> {
    fn play(&mut self, repeat: Repeat) -> Result<(), End> {
        if self.m.steps.is_empty() {
            return Ok(());
        }
        self.focus()?;
        self.shared.clock.lock().unwrap().resume();
        let runs = match repeat {
            Repeat::Once => 1,
            Repeat::Times(n) => n as u64,
            Repeat::For(_) | Repeat::Forever => u64::MAX,
        };
        let mut start = Duration::ZERO;
        for run in 0..runs {
            if run > 0 {
                let mut clock = self.shared.clock.lock().unwrap();
                start = next_run(start, self.shared.length, clock.played());
                clock.run = start;
            }
            let mut waited = 0;
            for step in &self.m.steps {
                waited += step.wait;
                self.wait_until(start + scale(waited, self.speed))?;
                match step.action {
                    // Everything after it happens that much later
                    Action::Watch(w) => start += self.watch(w)?,
                    action => self.act(action)?,
                }
            }
            self.release();
            self.shared.clock.lock().unwrap().loops += 1;
        }
        Ok(())
    }

    /// Stands still until it is on the screen. Gives the time that took.
    fn watch(&mut self, w: Watch) -> Result<Duration, End> {
        let now = |s: &Shared| s.clock.lock().unwrap().played();
        let began = now(self.shared);
        self.shared.clock.lock().unwrap().waiting = Some(began);
        win::normal_priority();
        let limit = Duration::from_secs(w.limit as u64);
        let result = loop {
            let look = Instant::now();
            let clicks = self.clicks(w.look);
            // Our own window is not in the picture, but it would get the click
            if let Some(at) = self.sees(w.look).filter(|at| !clicks || !win::is_ours(win::window_at(at.0, at.1))) {
                break if clicks { self.click(at) } else { Ok(()) };
            }
            let left = limit.saturating_sub(now(self.shared).saturating_sub(began));
            if left.is_zero() {
                break if w.go_on { Ok(()) } else { Err(End::NotSeen) };
            }
            // A big screen takes long to search, so rest longer to stay light
            let rest = (look.elapsed() * 2).max(GLANCE).min(left);
            if let Err(end) = self.wait_until(now(self.shared) + rest) {
                break Err(end);
            }
        };
        win::top_priority();
        let mut clock = self.shared.clock.lock().unwrap();
        clock.waiting = None;
        let took = clock.played().saturating_sub(began);
        clock.run += took;
        result.map(|()| took)
    }

    fn clicks(&self, look: Look) -> bool {
        matches!(look, Look::Picture(i) if self.m.pictures.get(i).is_some_and(|p| p.click))
    }

    /// Clicks this place on the screen
    fn click(&mut self, (x, y): (i32, i32)) -> Result<(), End> {
        let wait = |run: &mut Self, ms| {
            let due = run.shared.clock.lock().unwrap().played() + Duration::from_millis(ms);
            run.wait_until(due)
        };
        // As recorded, so after a pause the mouse goes back there
        let (x, y) = match (&self.window, &self.m.target) {
            (Some(window), Some(target)) => recorded_at(target, window.place, x, y),
            _ => (x, y),
        };
        // Roblox often ignores a click if the mouse jumped there and did not move again, so it lands next to it first
        self.act(Action::Move { x: x - 2, y: y - 2 })?;
        wait(self, 30)?;
        self.act(Action::Move { x, y })?;
        wait(self, 70)?;
        self.act(Action::Button { button: Button::Left, down: true })?;
        wait(self, 50)?;
        self.act(Action::Button { button: Button::Left, down: false })
    }

    /// Where on the screen it is
    fn sees(&self, look: Look) -> Option<(i32, i32)> {
        match look {
            Look::Color { x, y, rgb } => {
                let (x, y) = self.on_screen(x, y);
                // Outside every screen Windows gives black
                let there = win::on_a_monitor(x, y);
                (there && screenshot::copy(win::Place { x, y, width: 1, height: 1 }).is_ok_and(|s| same_color(s.rgb(0, 0), rgb))).then_some((x, y))
            }
            // shortcut: only up to about 12% smaller or larger, add sizes in look.rs if games need more
            Look::Picture(i) => {
                let place = self.window.as_ref().map_or_else(win::screen, |w| w.place);
                let finder = self.pictures.get(i)?.get_or_init(|| Finder::with_sizes(&self.m.pictures[i])).as_ref()?;
                let stop = &self.shared.stop;
                let (x, y) = finder.spot(&screenshot::copy(place).ok()?, || stop.load(SeqCst))?;
                Some((place.x + x as i32, place.y + y as i32))
            }
        }
    }

    /// Recorded position to where that is now
    fn on_screen(&self, x: i32, y: i32) -> (i32, i32) {
        match (&self.window, &self.m.target) {
            (Some(window), Some(target)) => to_screen(x, y, (target.width, target.height), window.place),
            _ => (x, y),
        }
    }

    fn wait_until(&mut self, due: Duration) -> Result<(), End> {
        loop {
            if self.shared.stop.load(SeqCst) {
                return Err(End::Stopped);
            }
            if self.shared.paused.load(SeqCst) {
                self.pause()?;
            }
            self.look()?;
            let now = self.shared.clock.lock().unwrap().played();
            if now >= self.limit {
                return Err(End::Finished);
            }
            if now >= due {
                // After a long stall carry on from here instead of rushing to catch up
                if now - due > STALL {
                    self.shared.clock.lock().unwrap().start += now - due;
                }
                return Ok(());
            }
            let mut left = due.min(self.limit) - now;
            if self.window.is_some() {
                left = left.min(LOOK);
            }
            self.sleeper.sleep(left, &self.shared.wake);
        }
    }

    fn pause(&mut self) -> Result<(), End> {
        self.shared.clock.lock().unwrap().freeze();
        let held = self.held.clone();
        self.release();
        while self.shared.paused.load(SeqCst) {
            self.shared.wake.wait();
            if self.shared.stop.load(SeqCst) {
                return Err(End::Stopped);
            }
        }
        self.focus()?;
        for action in self.cursor.into_iter().chain(held) {
            self.act(action)?;
        }
        self.shared.clock.lock().unwrap().resume();
        Ok(())
    }

    /// Brings the macro's window to the front
    fn focus(&mut self) -> Result<(), End> {
        let Some(target) = &self.m.target else { return Ok(()) };
        let hwnd = match &self.window {
            Some(window) => window.hwnd,
            None => win::find(target).ok_or(End::WindowMissing)?,
        };
        for _ in 0..100 {
            if unsafe { IsWindow(hwnd) } == 0 {
                return Err(End::WindowMissing);
            }
            if win::to_front(hwnd) {
                if self.window.is_none() {
                    win::restore_size(hwnd, target.width, target.height);
                }
                let place = win::place(hwnd).ok_or(End::WindowMissing)?;
                self.window = Some(Window { hwnd, place, looked: Some(Instant::now()) });
                return Ok(());
            }
            self.sleeper.sleep(Duration::from_millis(10), &self.shared.wake);
            if self.shared.stop.load(SeqCst) {
                return Err(End::Stopped);
            }
        }
        Err(End::Blocked)
    }

    /// Checks now and then where the window is
    fn look(&mut self) -> Result<(), End> {
        let Some(window) = &mut self.window else { return Ok(()) };
        if window.looked.is_some_and(|t| t.elapsed() < LOOK) {
            return Ok(());
        }
        let place = win::place(window.hwnd).ok_or(End::WindowMissing)?;
        // While a button is down the macro may be dragging this window, and following it would run away
        if !self.held.iter().any(|h| matches!(h, Action::Button { .. })) {
            window.place = place;
        }
        window.looked = Some(Instant::now());
        Ok(())
    }

    fn act(&mut self, action: Action) -> Result<(), End> {
        if self.nowhere.leaves_out(action) {
            return Ok(());
        }
        track(&mut self.held, action);
        let mut on_screen = action;
        match action {
            Action::Move { x, y } => {
                self.cursor = Some(action);
                let (x, y) = self.on_screen(x, y);
                self.nowhere.now = !win::near_a_monitor(x, y);
                on_screen = Action::Move { x, y };
            }
            // With the cursor locked by the game there is no position to go back to
            Action::MoveBy { .. } if !self.held.contains(&Action::Button { button: Button::Right, down: true }) => {
                self.cursor = None;
            }
            Action::Button { down: false, .. } => {
                if let Some(window) = &mut self.window {
                    window.looked = None;
                }
            }
            _ => {}
        }
        if win::send(&[win::input(on_screen)]) { Ok(()) } else { Err(End::Blocked) }
    }

    fn release(&mut self) {
        // An administrator window in front can refuse it, so try for a second
        for _ in 0..20 {
            self.held.reverse();
            self.held.retain(|&pressed| !win::send(&[win::input(released(pressed))]));
            self.held.reverse();
            if self.held.is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        self.held.clear();
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Step, screenshot::Screenshot, target::{self, win::testing::*}};
    use std::sync::{OnceLock, mpsc};
    use windows_sys::Win32::{System::Threading::GetCurrentThread, UI::WindowsAndMessaging::*};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    fn steps(list: &[(u64, Action)]) -> Arc<Macro> {
        Arc::new(Macro { steps: list.iter().map(|&(wait, action)| Step { wait, action }).collect(), ..Default::default() })
    }
    fn options(repeat: Repeat) -> PlayOptions {
        PlayOptions { repeat, speed: 1.0 }
    }
    /// Plays it and gives the end
    fn play(m: Arc<Macro>, o: PlayOptions) -> (Player, mpsc::Receiver<(End, Progress)>) {
        let (send, end) = mpsc::channel();
        (Player::start(m, o, move |e, p| send.send((e, p)).unwrap()), end)
    }

    #[test]
    fn schedule() {
        assert_eq!(scale(3_000_000, 2.0), ms(1500));
        assert_eq!(scale(1, 0.5), Duration::from_micros(2));
        // From the planned start, not from the late now
        assert_eq!(next_run(ms(10), ms(5), ms(17)), ms(15));
        assert_eq!(next_run(ms(10), Duration::ZERO, ms(17)), ms(18));
    }

    #[test]
    fn positions_follow_and_scale_with_the_window() {
        let place = win::Place { x: -500, y: 30, width: 1600, height: 900 };
        assert_eq!(to_screen(10, 20, (1600, 900), place), (-490, 50));
        assert_eq!(to_screen(10, -15, (800, 450), place), (-480, 0));
        assert_eq!(to_screen(10, 20, (0, 0), place), (-490, 50));
    }

    #[test]
    fn clicks_outside_every_screen_are_left_out() {
        let press = |button, down| Action::Button { button, down };
        let mut n = Nowhere::default();
        // Pressed on the screen, so it must be let go outside
        assert!(!n.leaves_out(press(Button::Left, true)));
        n.now = true;
        assert!(!n.leaves_out(press(Button::Left, false)));
        // The other way round
        assert!(n.leaves_out(press(Button::Left, true)) && n.leaves_out(Action::Wheel { delta: 120, sideways: false }));
        assert!(!n.leaves_out(key(F13, true)) && !n.leaves_out(press(Button::Right, false)));
        assert!(!n.leaves_out(Action::MoveBy { dx: 5, dy: 0 }) && n.leaves_out(press(Button::Middle, true)));
        n.now = false;
        assert!(n.leaves_out(press(Button::Middle, false)) && n.leaves_out(press(Button::Left, false)));
        assert!(!n.leaves_out(press(Button::Left, true)) && !n.leaves_out(press(Button::Left, false)));
    }

    #[test]
    fn held_list() {
        let mut held = Vec::new();
        for a in [key(F13, true), key(F14, true), key(F13, true), Action::Move { x: 1, y: 1 }, key(F14, false)] {
            track(&mut held, a);
        }
        assert_eq!(held, [key(F13, true)]);
    }

    #[test]
    fn nothing_to_play_ends_at_once() {
        let (_player, end) = play(steps(&[]), options(Repeat::Forever));
        assert_eq!(end.recv_timeout(ms(500)).unwrap().0, End::Finished);
    }

    #[test]
    #[ignore]
    fn real_timing_and_cpu() {
        let mut list = Vec::new();
        let mut total = 0;
        let mut n = 0u64;
        while total < 5_000_000 {
            let wait = 1000 + (n * 7919) % 4001;
            list.push((wait, key(if n / 2 % 2 == 0 { F13 } else { F14 }, n % 2 == 0)));
            total += wait;
            n += 1;
        }
        let per_micro = cycles_per_micro();
        let watch = KeyWatch::start();
        let (send, end) = mpsc::channel();
        let player = Player::start(steps(&list), options(Repeat::Once), move |e, p| {
            send.send((e, p, cycles(unsafe { GetCurrentThread() }))).unwrap();
        });
        let (how, progress, used) = end.recv_timeout(ms(8000)).unwrap();
        assert_eq!((how, progress.loops, progress.position), (End::Finished, 1, 1.0));
        let start = player.0.clock.lock().unwrap().start;
        let seen = watch.stop();
        assert_eq!(seen.len(), list.len());
        let mut due = 0;
        let mut late: Vec<i64> = seen.iter().zip(&list).map(|(s, l)| {
            due += l.0;
            s.0.duration_since(start).as_micros() as i64 - due as i64
        }).collect();
        let last = *late.last().unwrap();
        late.sort();
        let cpu = used as f64 / per_micro / total as f64 * 100.0;
        println!(
            "{} steps in 5 s, late by median {} us, 99% {} us, worst {} us, last step {} us. CPU {cpu:.2}% of one core",
            late.len(), late[late.len() / 2], late[late.len() * 99 / 100], late[late.len() - 1], last,
        );
    }

    #[test]
    #[ignore]
    fn stop_interrupts_a_long_wait_and_releases() {
        for paused in [false, true] {
            let watch = KeyWatch::start();
            let (player, end) = play(steps(&[(0, key(F13, true)), (60_000_000, key(F13, false))]), options(Repeat::Forever));
            thread::sleep(ms(100));
            player.set_paused(paused);
            thread::sleep(ms(50));
            let before = Instant::now();
            player.stop();
            println!("stop took {:?}, paused: {paused}", before.elapsed());
            player.stop();
            assert_eq!(end.recv_timeout(ms(500)).unwrap().0, End::Stopped);
            let seen: Vec<_> = watch.stop().iter().map(|s| (s.1, s.2)).collect();
            assert_eq!(seen, [(F13.vk, true), (F13.vk, false)]);
        }
    }

    #[test]
    #[ignore]
    fn stop_from_inside_on_end() {
        static PLAYER: OnceLock<Player> = OnceLock::new();
        let (send, done) = mpsc::channel();
        PLAYER.get_or_init(|| Player::start(steps(&[(50_000, key(F13, false))]), options(Repeat::Once), move |e, _| {
            PLAYER.get().unwrap().stop();
            send.send(e).unwrap();
        }));
        assert_eq!(done.recv_timeout(ms(1000)), Ok(End::Finished));
    }

    #[test]
    #[ignore]
    fn pause_lets_go_and_presses_again() {
        let watch = KeyWatch::start();
        let (player, end) = play(steps(&[(0, key(F13, true)), (300_000, key(F13, false))]), options(Repeat::Once));
        thread::sleep(ms(100));
        player.set_paused(true);
        thread::sleep(ms(50));
        let before = player.progress().elapsed;
        thread::sleep(ms(400));
        assert_eq!(player.progress().elapsed, before);
        player.set_paused(false);
        let (how, progress) = end.recv_timeout(ms(1000)).unwrap();
        assert_eq!(how, End::Finished);
        assert!((295..330).contains(&progress.elapsed.as_millis()), "{progress:?}");
        let downs: Vec<_> = watch.stop().iter().map(|s| s.2).collect();
        assert_eq!(downs, [true, false, true, false]);
    }

    #[test]
    #[ignore]
    fn time_limit_and_short_loops() {
        let (_p, end) = play(steps(&[(60_000_000, key(F13, false))]), options(Repeat::For(ms(200))));
        let (how, progress) = end.recv_timeout(ms(1000)).unwrap();
        assert_eq!((how, progress.loops), (End::Finished, 0));
        assert!((200..215).contains(&progress.elapsed.as_millis()), "{progress:?}");

        // No waiting at all, forever
        let per_micro = cycles_per_micro();
        let (send, end) = mpsc::channel();
        let player = Player::start(steps(&[(0, Action::MoveBy { dx: 0, dy: 0 })]), options(Repeat::Forever), move |_, p| {
            send.send((p.loops, cycles(unsafe { GetCurrentThread() }))).unwrap();
        });
        thread::sleep(ms(500));
        player.stop();
        let (loops, used) = end.recv_timeout(ms(500)).unwrap();
        println!("empty loop: {loops} runs in 500 ms, CPU {:.1}% of one core", used as f64 / per_micro / 5000.0);
        assert!(loops <= 501);

        let (_p, end) = play(steps(&[(10_000, key(F13, false))]), PlayOptions { repeat: Repeat::Times(10), speed: 2.0 });
        let (_, progress) = end.recv_timeout(ms(500)).unwrap();
        assert_eq!(progress.loops, 10);
        assert!((50..60).contains(&progress.elapsed.as_millis()), "{progress:?}");
    }

    fn watch(look: Look, limit: u32, go_on: bool) -> Action {
        Action::Watch(Watch { look, limit, go_on })
    }

    #[test]
    fn stops_at_once_with_large_pictures() {
        let shot = Screenshot::new(1000, 1000, (0..1_000_000).flat_map(|i| [if (i % 1000 / 6 + i / 5000) % 2 == 0 { 230 } else { 30 }; 3]).collect());
        let steps = (0..5).map(|i| Step { wait: 60_000_000, action: watch(Look::Picture(i), 5, false) }).collect();
        let m = Macro { steps, pictures: vec![Arc::new(shot.into()); 5], target: None };
        let (player, end) = play(Arc::new(m), options(Repeat::Once));
        let start = Instant::now();
        player.stop();
        assert!(start.elapsed() < ms(500), "{:?}", start.elapsed());
        assert_eq!(end.recv().unwrap().0, End::Stopped);
    }

    #[test]
    fn gives_up_and_stops_while_waiting() {
        // There is no picture 0, so it never shows up
        let never = |go_on| steps(&[(0, watch(Look::Picture(0), 1, go_on)), (100_000, Action::MoveBy { dx: 0, dy: 0 })]);
        let (player, end) = play(never(false), options(Repeat::Once));
        thread::sleep(ms(300));
        let p = player.progress();
        assert!(p.waiting && p.position < 0.01, "{p:?}");
        let (how, p) = end.recv_timeout(ms(3000)).unwrap();
        assert_eq!((how, p.waiting), (End::NotSeen, false));
        assert!((1000..1400).contains(&p.elapsed.as_millis()), "{p:?}");

        let (_player, end) = play(never(true), options(Repeat::Times(2)));
        let (how, p) = end.recv_timeout(ms(5000)).unwrap();
        assert_eq!((how, p.loops, p.position), (End::Finished, 2, 1.0));
        assert!((2200..2900).contains(&p.elapsed.as_millis()), "{p:?}");

        let (player, end) = play(steps(&[(0, watch(Look::Picture(0), 3600, false))]), options(Repeat::Forever));
        thread::sleep(ms(100));
        let before = Instant::now();
        player.stop();
        assert!(before.elapsed() < ms(300));
        assert_eq!(end.recv_timeout(ms(500)).unwrap().0, End::Stopped);
        let (_player, end) = play(steps(&[(0, watch(Look::Picture(0), 3600, false))]), options(Repeat::For(ms(200))));
        assert_eq!(end.recv_timeout(ms(1500)).unwrap().0, End::Finished);
    }

    /// Shows a small window for a moment, first to take its picture and then to be seen
    #[test]
    #[ignore]
    fn sees_a_color_and_a_picture_appear() {
        let _pixels = win::real_pixels();
        let front = unsafe { GetForegroundWindow() };
        let open = || {
            let w = TestWindow::open(false);
            thread::sleep(ms(400));
            let mut r = windows_sys::Win32::Foundation::RECT::default();
            unsafe { GetWindowRect(w.hwnd as HWND, &mut r) };
            // The whole window, because the title makes it unlike anything else
            let shot = screenshot::copy(win::Place { x: r.left + 8, y: r.top, width: r.right - r.left - 16, height: r.bottom - r.top - 8 });
            (w, r, shot.unwrap())
        };
        // Only the first window of a program opens in front, and its title looks different
        drop(open());
        let (window, r, shot) = open();
        let (x, y) = (r.left + 100, r.top + 80);
        let color = Look::Color { x, y, rgb: shot.rgb(92, 80) };
        drop(window);
        thread::sleep(ms(400));
        let behind = screenshot::copy(win::Place { x, y, width: 1, height: 1 }).unwrap().rgb(0, 0);
        for look in [color, Look::Picture(0)] {
            if look == color && same_color(behind, shot.rgb(92, 80)) {
                println!("skipped the color, it was already there");
                continue;
            }
            let m = Macro { pictures: vec![Arc::new(shot.clone().into())], ..Macro::clone(&steps(&[(0, watch(look, 10, false))])) };
            let (player, end) = play(Arc::new(m), options(Repeat::Once));
            thread::sleep(ms(1000));
            assert!(player.progress().waiting, "{look:?} was seen too early");
            let began = Instant::now();
            let (window, ..) = open();
            assert_eq!(end.recv_timeout(ms(5000)).unwrap().0, End::Finished, "{look:?}");
            println!("{look:?} seen {:?} after it opened", began.elapsed());
            drop(window);
            thread::sleep(ms(400));
        }
        win::to_front(front);
    }

    /// Someone may touch the mouse meanwhile, so a wrong pixel gets a few more tries
    #[test]
    #[ignore]
    fn moves_land_on_the_exact_pixel() {
        let _pixels = win::real_pixels();
        let home = win::cursor();
        for (dx, dy) in [(3, 0), (2, 1), (-1, 2), (-3, -3), (1, -2), (0, 0)] {
            let to = (home.0 + dx, home.1 + dy);
            let landed = (0..5).any(|_| {
                win::send(&[win::input(Action::Move { x: to.0, y: to.1 })]);
                // Windows can take a moment to move the cursor
                thread::sleep(ms(30));
                win::cursor() == to
            });
            assert!(landed, "wanted {to:?}, got {:?}", win::cursor());
        }
    }

    /// Puts a small window under the cursor and nudges it 3 pixels while a macro plays
    #[test]
    #[ignore]
    fn follows_a_window_that_moves() {
        let _pixels = win::real_pixels();
        let front = unsafe { GetForegroundWindow() };
        let home = win::cursor();
        let window = TestWindow::open(false);
        let hwnd = window.hwnd as HWND;
        let shift = |dx: i32, dy: i32| unsafe {
            let mut r = windows_sys::Win32::Foundation::RECT::default();
            GetWindowRect(hwnd, &mut r);
            SetWindowPos(hwnd, std::ptr::null_mut(), r.left + dx, r.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        };
        let place = win::place(hwnd).unwrap();
        shift(home.0 - place.x - 10, home.1 - place.y - 10);
        let to = Action::Move { x: 10, y: 10 };
        let m = Macro { target: win::describe(hwnd), ..Macro::clone(&steps(&[(0, to), (300_000, to)])) };
        let (_p, end) = play(Arc::new(m), options(Repeat::Once));
        thread::sleep(ms(100));
        let first = win::cursor();
        shift(3, 2);
        assert_eq!(end.recv_timeout(ms(1500)).unwrap().0, End::Finished);
        // Windows can take a moment to move the cursor
        thread::sleep(ms(30));
        let second = win::cursor();
        win::send(&[win::input(Action::Move { x: home.0, y: home.1 })]);
        win::to_front(front);
        assert_eq!((first, second), (home, (home.0 + 3, home.1 + 2)));
    }

    /// Shows a small window for a moment, normal and maximized
    #[test]
    #[ignore]
    fn gives_the_window_its_size_back() {
        let _pixels = win::real_pixels();
        let front = unsafe { GetForegroundWindow() };
        let window = TestWindow::open(false);
        let hwnd = window.hwnd as HWND;
        let target = win::describe(hwnd).unwrap();
        for (target, show) in [
            (crate::model::Target { width: 420, height: 230, ..target.clone() }, SW_RESTORE),
            (target.clone(), SW_MAXIMIZE),
            // Too large for any monitor, so it stays as it is
            (crate::model::Target { width: 90_000, ..target.clone() }, SW_RESTORE),
        ] {
            unsafe { ShowWindow(hwnd, show) };
            thread::sleep(ms(300));
            let before = win::place(hwnd).unwrap();
            let m = Macro { target: Some(target.clone()), ..Macro::clone(&steps(&[(1000, key(F13, false))])) };
            let (_p, end) = play(Arc::new(m), options(Repeat::Once));
            assert_eq!(end.recv_timeout(ms(4000)).unwrap().0, End::Finished);
            let p = win::place(hwnd).unwrap();
            let want = if target.width == 90_000 { (before.width, before.height) } else { (target.width, target.height) };
            assert_eq!((p.width, p.height), want);
        }
        win::to_front(front);
    }

    /// Shows a small window for about a second
    #[test]
    #[ignore]
    fn follows_the_window_and_notices_it_close() {
        let _pixels = win::real_pixels();
        let front = unsafe { GetForegroundWindow() };
        let home = win::cursor();
        let mut window = TestWindow::open(true);
        let hwnd = window.hwnd as HWND;
        let target = win::describe(hwnd).unwrap();
        assert_eq!(target.title, "ReTrack test");
        let place = win::place(hwnd).unwrap();
        assert_eq!(target::recorded(&target, place.x + 3, place.y + 4), Some((3, 4)));

        // Turning the camera: movement must arrive as recorded, even with pointer acceleration on
        let turns = [(1, 0), (7, -3), (-20, 11), (13, -9), (-1, 1)];
        let list: Vec<_> = turns.iter().map(|&(dx, dy)| (2000, Action::MoveBy { dx, dy })).collect();
        let (_p, end) = play(steps(&list), options(Repeat::Once));
        assert_eq!(end.recv_timeout(ms(500)).unwrap().0, End::Finished);
        thread::sleep(ms(50));
        assert_eq!(window.raw.try_iter().collect::<Vec<_>>(), turns);
        win::send(&[win::input(Action::Move { x: home.0, y: home.1 })]);

        // Minimized first, so it has to be restored
        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        let m = Macro { target: Some(target), ..Macro::clone(&steps(&[(60_000_000, key(F13, false))])) };
        let (player, end) = play(Arc::new(m), options(Repeat::Once));
        let began = Instant::now();
        while unsafe { GetForegroundWindow() } != hwnd && began.elapsed() < ms(1500) {
            thread::sleep(ms(5));
        }
        println!("in front after {:?}", began.elapsed());
        assert_eq!(unsafe { GetForegroundWindow() }, hwnd);
        thread::sleep(ms(300));
        assert!(player.progress().elapsed > ms(100));
        window.close();
        let closed = Instant::now();
        assert_eq!(end.recv_timeout(ms(1000)).unwrap().0, End::WindowMissing);
        println!("noticed it closed after {:?}", closed.elapsed());
        win::to_front(front);
    }
}
