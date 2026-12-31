use crate::{
    model::{Action, Button},
    target::win,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct ClickOptions {
    pub interval: Duration,
    pub button: Button,
    /// Screen position, or None for wherever the cursor is
    pub at: Option<(i32, i32)>,
}

pub struct Clicker {
    stop: Arc<win::Event>,
    count: Arc<AtomicU64>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Clicker {
    pub fn start(o: ClickOptions) -> Clicker {
        let stop = Arc::new(win::Event::new(true));
        let count = Arc::new(AtomicU64::new(0));
        let (stopped, clicks) = (stop.clone(), count.clone());
        let thread = thread::spawn(move || {
            let _pixels = win::real_pixels();
            win::top_priority();
            let sleeper = win::Sleeper::new();
            let interval = o.interval.max(Duration::from_millis(1));
            let mut due = Instant::now();
            while !sleeper.sleep(due.saturating_duration_since(Instant::now()), &stopped) {
                if click(o) {
                    clicks.fetch_add(1, Relaxed);
                }
                due = next(due, interval, Instant::now());
            }
        });
        Clicker { stop, count, thread: Mutex::new(Some(thread)) }
    }
    pub fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }
    /// Returns once no more clicks will be sent
    pub fn stop(&self) {
        self.stop.set();
        // The lock is kept while joining, so a second caller waits too
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Clicker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Keeps the rhythm, but drops missed clicks instead of sending them all at once
fn next(due: Instant, interval: Duration, now: Instant) -> Instant {
    if now > due + interval * 2 { now + interval } else { due + interval }
}

fn click(o: ClickOptions) -> bool {
    let (x, y) = o.at.unwrap_or_else(win::cursor);
    // Never click ReTrack itself, its start button would be pressed again
    if win::is_ours(win::window_at(x, y)) {
        return false;
    }
    // Windows would click at the nearest edge instead
    if o.at.is_some() && !win::on_a_monitor(x, y) {
        return false;
    }
    let press = |down| win::input(Action::Button { button: o.button, down });
    match o.at {
        Some(_) => win::send(&[win::input(Action::Move { x, y }), press(true), press(false)]),
        None => win::send(&[press(true), press(false)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use win::testing::TestWindow;

    #[test]
    fn late_clicks_are_dropped() {
        let start = Instant::now();
        let ms = |n| Duration::from_millis(n);
        assert_eq!(next(start, ms(10), start + ms(4)), start + ms(10));
        assert_eq!(next(start, ms(10), start + ms(15)), start + ms(10));
        assert_eq!(next(start, ms(10), start + ms(95)), start + ms(105));
    }

    /// Sends no clicks if all is well, and else only into its own window
    #[test]
    #[ignore]
    fn never_clicks_our_own_window() {
        let _pixels = win::real_pixels();
        let window = TestWindow::open(false);
        let place = win::place(window.hwnd as _).unwrap();
        let at = (place.x + 50, place.y + 30);
        thread::sleep(Duration::from_millis(100));
        assert!(win::is_ours(win::window_at(at.0, at.1)), "the test window is covered");
        let cursor = win::cursor();
        let c = Clicker::start(ClickOptions { interval: Duration::ZERO, button: Button::Left, at: Some(at) });
        thread::sleep(Duration::from_millis(100));
        c.stop();
        assert_eq!(c.count(), 0);
        println!("cursor before {cursor:?}, after {:?}", win::cursor());

        let c = Clicker::start(ClickOptions { interval: Duration::from_secs(60), button: Button::Left, at: Some(at) });
        thread::sleep(Duration::from_millis(50));
        let before = Instant::now();
        c.stop();
        println!("stop during a 60 s wait took {:?}", before.elapsed());
        c.stop();
    }
}
