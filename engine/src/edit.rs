use crate::format::MAX_TIME;
use crate::model::{Action, Button, Key, Look, Macro, Step, Watch};
use crate::look::Picture;
use std::{collections::HashMap, ops::Range, sync::Arc};

/// Seconds a new step waits for something on the screen
pub(crate) const GIVE_UP: u32 = 60;

/// One line in the editor. A run of mouse moves is one line, and so is a click or key press with its release right after.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Steps this line stands for
    pub steps: Range<usize>,
    pub kind: Kind,
    /// Microseconds before the line starts
    pub wait: u64,
    /// Microseconds the line itself takes
    pub length: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Move { x: i32, y: i32 },
    Camera { dx: i32, dy: i32 },
    Click(Button), Press(Button), Release(Button),
    Tap(Key), KeyDown(Key), KeyUp(Key),
    Scroll { delta: i32, sideways: bool },
    Watch(Watch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Held { Button(Button), Scan(u16, bool), Vk(u16) }

/// Which key or button a step presses (true) or releases (false)
pub(crate) fn hold(a: &Action) -> Option<(Held, bool)> {
    match *a {
        Action::Button { button, down } => Some((Held::Button(button), down)),
        Action::Key { key: Key { scan: 0, vk, .. }, down } => Some((Held::Vk(vk), down)),
        Action::Key { key, down } => Some((Held::Scan(key.scan, key.extended), down)),
        _ => None,
    }
}

pub fn rows(m: &Macro) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut at = None; // Where the mouse is, once known
    let mut i = 0;
    while i < m.steps.len() {
        let start = i;
        i += 1;
        let kind = match m.steps[start].action {
            Action::Move { mut x, mut y } => {
                while let Some(&Step { action: Action::Move { x: nx, y: ny }, .. }) = m.steps.get(i) {
                    (x, y) = (nx, ny);
                    i += 1;
                }
                Kind::Move { x, y }
            }
            Action::MoveBy { mut dx, mut dy } => {
                while let Some(&Step { action: Action::MoveBy { dx: nx, dy: ny }, .. }) = m.steps.get(i) {
                    (dx, dy) = (dx.saturating_add(nx), dy.saturating_add(ny));
                    i += 1;
                }
                Kind::Camera { dx, dy }
            }
            Action::Wheel { delta, sideways } => Kind::Scroll { delta, sideways },
            Action::Watch(w) => Kind::Watch(w),
            Action::Button { button, down } => match quick_release(m, start, at) {
                Some(end) => {
                    i = end + 1;
                    Kind::Click(button)
                }
                None if down => Kind::Press(button),
                None => Kind::Release(button),
            },
            Action::Key { key, down } => match quick_release(m, start, at) {
                Some(end) => {
                    i = end + 1;
                    Kind::Tap(key)
                }
                None if down => Kind::KeyDown(key),
                None => Kind::KeyUp(key),
            },
        };
        for s in &m.steps[start..i] {
            match s.action {
                Action::Move { x, y } => at = Some((x, y)),
                Action::MoveBy { .. } => at = None,
                _ => {}
            }
        }
        let length = m.steps[start + 1..i].iter().map(|s| s.wait).sum();
        rows.push(Row { steps: start..i, kind, wait: m.steps[start].wait, length });
    }
    rows
}

/// The release that belongs to the press at start, if it is quick and the mouse stays almost still
fn quick_release(m: &Macro, start: usize, mut at: Option<(i32, i32)>) -> Option<usize> {
    let (id, true) = hold(&m.steps[start].action)? else { return None };
    let (mut time, mut moved) = (0u64, 0u32);
    for (i, s) in m.steps.iter().enumerate().skip(start + 1) {
        time = time.saturating_add(s.wait);
        if time >= 1_000_000 {
            return None;
        }
        moved = moved.saturating_add(match s.action {
            Action::Move { x, y } => {
                let (ox, oy) = at.replace((x, y))?;
                x.abs_diff(ox).max(y.abs_diff(oy))
            }
            Action::MoveBy { dx, dy } => dx.unsigned_abs().max(dy.unsigned_abs()),
            a => return (hold(&a) == Some((id, false))).then_some(i),
        });
        if moved > 3 {
            return None;
        }
    }
    None
}

/// Removes lines. Their time is removed too. A press whose release was removed (or the reverse) goes with it.
pub fn delete(m: &mut Macro, rows: &[Row]) {
    let len = m.steps.len();
    let mut chosen = vec![false; len];
    for r in rows {
        let end = r.steps.end.min(len);
        chosen[r.steps.start.min(end)..end].fill(true);
    }

    let mut gone = chosen.clone();
    // Steps of each key from its first press on, with repeats
    let mut open: HashMap<Held, Vec<usize>> = HashMap::new();
    let mut finish = |steps: &[usize], released: bool| {
        if chosen[steps[0]] || released && chosen[steps[steps.len() - 1]] {
            steps.iter().for_each(|i| gone[*i] = true);
        }
    };
    for (i, s) in m.steps.iter().enumerate() {
        match hold(&s.action) {
            Some((id, true)) => open.entry(id).or_default().push(i),
            Some((id, false)) => {
                if let Some(mut steps) = open.remove(&id) {
                    steps.push(i);
                    finish(&steps, true);
                }
            }
            None => {}
        }
    }
    open.values().for_each(|steps| finish(steps, false));

    // A partner that was not chosen itself leaves its time, so the rest stays in step
    let mut carry = 0;
    let mut i = 0;
    m.steps.retain_mut(|s| {
        let (gone, chosen) = (gone[i], chosen[i]);
        i += 1;
        if !gone {
            s.wait += std::mem::take(&mut carry);
        } else if !chosen {
            carry += s.wait;
        }
        !gone
    });
    // Nothing comes after it, so a movement that goes nowhere holds that time
    if carry > 0 && !m.steps.is_empty() {
        m.steps.push(Step { wait: carry, action: Action::MoveBy { dx: 0, dy: 0 } });
    }
    drop_unused_pictures(m);
}

fn drop_unused_pictures(m: &mut Macro) {
    let old = std::mem::take(&mut m.pictures);
    let mut place = vec![None; old.len()];
    for s in &mut m.steps {
        if let Action::Watch(Watch { look: Look::Picture(i), .. }) = &mut s.action {
            if let Some(picture) = old.get(*i) {
                *i = *place[*i].get_or_insert_with(|| {
                    m.pictures.push(picture.clone());
                    m.pictures.len() - 1
                });
            }
        }
    }
}

/// Changes the steps in these lines that wait for the screen
pub fn change_watches(m: &mut Macro, rows: &[Row], f: impl Fn(&mut Watch)) {
    for r in rows {
        if let Some(Step { action: Action::Watch(w), .. }) = m.steps.get_mut(r.steps.start) {
            f(w);
        }
    }
}

pub fn set_wait(m: &mut Macro, rows: &[Row], wait: u64) {
    for r in rows {
        if let Some(s) = m.steps.get_mut(r.steps.start) {
            s.wait = wait.min(MAX_TIME);
        }
    }
}

/// Adds a click or key press before step index at (100 ms wait, 50 ms held)
pub fn insert_click(m: &mut Macro, at: usize, x: i32, y: i32, b: Button) {
    insert(m, at, [
        // Roblox often ignores a click if the mouse jumped there and did not move again, so it lands next to it first
        Step { wait: 0, action: Action::Move { x: x - 2, y: y - 2 } },
        Step { wait: 30_000, action: Action::Move { x, y } },
        Step { wait: 100_000, action: Action::Button { button: b, down: true } },
        Step { wait: 50_000, action: Action::Button { button: b, down: false } },
    ]);
}

pub fn insert_key(m: &mut Macro, at: usize, key: Key) {
    insert(m, at, [
        Step { wait: 100_000, action: Action::Key { key, down: true } },
        Step { wait: 50_000, action: Action::Key { key, down: false } },
    ]);
}

pub fn insert_color(m: &mut Macro, at: usize, x: i32, y: i32, rgb: [u8; 3]) {
    insert_watch(m, at, Look::Color { x, y, rgb });
}

pub fn insert_picture(m: &mut Macro, at: usize, picture: Picture) {
    m.pictures.push(Arc::new(picture));
    insert_watch(m, at, Look::Picture(m.pictures.len() - 1));
}

fn insert_watch(m: &mut Macro, at: usize, look: Look) {
    insert(m, at, [Step { wait: 0, action: Action::Watch(Watch { look, limit: GIVE_UP, go_on: false }) }]);
}

fn insert<const N: usize>(m: &mut Macro, at: usize, steps: [Step; N]) {
    let at = at.min(m.steps.len());
    m.steps.splice(at..at, steps);
}

/// Drops mouse moves that make no visible difference: path stays within 1 pixel and 8 ms. Total time stays the same.
pub fn simplify(m: &mut Macro) {
    type Point = (i32, i32);
    let mut out: Vec<Step> = Vec::with_capacity(m.steps.len());
    let mut from: Option<Point> = None; // Last kept position
    let mut last: Option<(u64, Point)> = None; // Newest move, not decided yet
    let mut dropped: Vec<(u64, Point)> = Vec::new(); // Left out since then, away from it
    let mut now = 0u64;
    let mut kept_at = 0u64;
    let mut keep = |time: u64, action: Action| {
        out.push(Step { wait: time - kept_at, action });
        kept_at = time;
    };

    for s in &m.steps {
        now = now.saturating_add(s.wait);
        let to = match s.action {
            Action::Move { x, y } => Some((x, y)),
            _ => None,
        };
        if let Some((time, p)) = last.take() {
            let skip = to.zip(from).is_some_and(|(to, from)| {
                if distance(p, from, from) > 1.0 {
                    dropped.push((time, p));
                }
                // The cap keeps this quick when many moves share one moment
                dropped.len() <= 64 && dropped.iter().all(|(t, p)| now - t <= 8_000 && distance(*p, from, to) <= 1.0)
            });
            if !skip {
                keep(time, Action::Move { x: p.0, y: p.1 });
                from = Some(p);
                dropped.clear();
            }
        }
        match to {
            Some(p) => last = Some((now, p)),
            None => {
                keep(now, s.action);
                if let Action::MoveBy { .. } = s.action {
                    from = None;
                }
            }
        }
    }
    if let Some((time, (x, y))) = last {
        keep(time, Action::Move { x, y });
    }
    m.steps = out;
}

/// From p to the line between a and b
fn distance(p: (i32, i32), a: (i32, i32), b: (i32, i32)) -> f64 {
    let (px, py) = (p.0 as f64 - a.0 as f64, p.1 as f64 - a.1 as f64);
    let (bx, by) = (b.0 as f64 - a.0 as f64, b.1 as f64 - a.1 as f64);
    let long = bx * bx + by * by;
    let t = if long == 0.0 { 0.0 } else { ((px * bx + py * by) / long).clamp(0.0, 1.0) };
    (px - t * bx).hypot(py - t * by)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const A: Key = Key { scan: 30, extended: false, vk: 65 };
    const B: Key = Key { scan: 48, extended: false, vk: 66 };
    const L: Button = Button::Left;

    fn mv(x: i32, y: i32) -> Action { Action::Move { x, y } }
    fn key(key: Key, down: bool) -> Action { Action::Key { key, down } }
    fn btn(down: bool) -> Action { Action::Button { button: L, down } }
    /// Waits in milliseconds
    fn mac(steps: &[(u64, Action)]) -> Macro {
        Macro { steps: steps.iter().map(|&(ms, action)| Step { wait: ms * 1000, action }).collect(), ..Default::default() }
    }
    fn kinds(m: &Macro) -> Vec<Kind> { rows(m).into_iter().map(|r| r.kind).collect() }

    fn random(n: usize, seed: &mut u32) -> Macro {
        let mut next = |max: u32| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (*seed >> 8) % max
        };
        let (mut x, mut y) = (0, 0);
        let steps = (0..n).map(|_| {
            let wait = next(4) as u64;
            let action = match next(24) {
                0 => btn(next(2) == 0),
                1 => key(A, next(2) == 0),
                2 => key(B, next(2) == 0),
                3 => Action::MoveBy { dx: next(5) as i32 - 2, dy: 1 },
                4 => Action::Wheel { delta: 120, sideways: false },
                _ => {
                    x += next(7) as i32 - 3;
                    y += next(5) as i32 - 2;
                    mv(x, y)
                }
            };
            (wait, action)
        });
        mac(&steps.collect::<Vec<_>>())
    }

    #[test]
    fn groups_rows() {
        let m = mac(&[
            (5, mv(1, 1)), (6, mv(9, 9)),
            (7, btn(true)), (8, mv(10, 9)), (9, mv(10, 11)), (10, btn(false)),
            (1, key(A, true)), (999, key(A, false)),
            (1, Action::MoveBy { dx: 2, dy: 3 }), (1, Action::MoveBy { dx: 2, dy: -5 }),
        ]);
        let got = rows(&m);
        assert_eq!(got, [
            Row { steps: 0..2, kind: Kind::Move { x: 9, y: 9 }, wait: 5000, length: 6000 },
            Row { steps: 2..6, kind: Kind::Click(L), wait: 7000, length: 27000 },
            Row { steps: 6..8, kind: Kind::Tap(A), wait: 1000, length: 999_000 },
            Row { steps: 8..10, kind: Kind::Camera { dx: 4, dy: -2 }, wait: 1000, length: 1000 },
        ]);
        // Too slow, moved too far, another key in between
        assert_eq!(kinds(&mac(&[(0, key(A, true)), (1000, key(A, false))])), [Kind::KeyDown(A), Kind::KeyUp(A)]);
        assert_eq!(
            kinds(&mac(&[(0, mv(0, 0)), (0, btn(true)), (1, mv(2, 0)), (1, mv(0, 0)), (1, btn(false))])),
            [Kind::Move { x: 0, y: 0 }, Kind::Press(L), Kind::Move { x: 0, y: 0 }, Kind::Release(L)]
        );
        assert_eq!(
            kinds(&mac(&[(0, key(A, true)), (1, key(B, true)), (1, key(A, false)), (1, key(B, false))])),
            [Kind::KeyDown(A), Kind::KeyDown(B), Kind::KeyUp(A), Kind::KeyUp(B)]
        );
    }

    #[test]
    fn deleting_a_hold_at_the_end_keeps_its_time() {
        let mut m = mac(&[(0, mv(1, 1)), (1000, btn(true)), (5000, btn(false))]);
        let r = rows(&m);
        delete(&mut m, &r[1..2]);
        assert_eq!((m.steps.len(), m.duration()), (2, 5_000_000));
        let r = rows(&m);
        delete(&mut m, &r);
        assert!(m.steps.is_empty());
    }

    #[test]
    fn delete_takes_the_partner() {
        let m = mac(&[(1, key(A, true)), (10, mv(5, 5)), (100, key(A, false)), (1000, mv(6, 6))]);
        for (row, left) in [(0, 1110), (2, 1011)] {
            let mut m = m.clone();
            let r = rows(&m);
            delete(&mut m, &r[row..=row]);
            assert_eq!(m.steps.iter().map(|s| s.action).collect::<Vec<_>>(), [mv(5, 5), mv(6, 6)]);
            assert_eq!(m.duration(), left * 1000);
        }
        // Lines from before a change must not crash
        let old = rows(&m);
        let mut short = mac(&[(1, mv(1, 1))]);
        delete(&mut short, &old);
        delete(&mut short, &old);
        set_wait(&mut short, &old, 5);
        assert!(short.steps.is_empty());
    }

    /// Presses that have no release after them
    fn stuck(m: &Macro) -> usize {
        let mut held = HashMap::new();
        for s in &m.steps {
            if let Some((id, down)) = hold(&s.action) {
                if down { held.insert(id, ()); } else { held.remove(&id); }
            }
        }
        held.len()
    }

    #[test]
    fn random_macros() {
        let mut seed = 7;
        for round in 0..3000 {
            let mut m = random(60, &mut seed);
            // End with everything released
            for a in [btn(false), key(A, false), key(B, false)] {
                m.steps.push(Step { wait: 1000, action: a });
            }
            let r = rows(&m);
            let mut next = 0;
            for row in &r {
                assert_eq!(row.steps.start, next);
                next = row.steps.end;
            }
            assert_eq!(next, m.steps.len());
            assert_eq!(r.iter().map(|r| r.wait + r.length).sum::<u64>(), m.duration());

            let mut cut = m.clone();
            let some: Vec<Row> = r.into_iter().skip(round % 3).step_by(round % 5 + 1).collect();
            delete(&mut cut, &some);
            assert_eq!(stuck(&cut), 0);

            let mut small = m.clone();
            simplify(&mut small);
            compare(&m, &small);
        }
    }

    /// Position at every change, as (time, x, y)
    fn track(m: &Macro) -> Vec<(u64, i32, i32)> {
        let mut now = 0;
        m.steps.iter().filter_map(|s| {
            now += s.wait;
            match s.action { Action::Move { x, y } => Some((now, x, y)), _ => None }
        }).collect()
    }

    /// Every other step with its time and the position it happens at
    fn others(m: &Macro) -> Vec<(u64, Action, Option<Action>)> {
        let (mut now, mut at) = (0, None);
        m.steps.iter().filter_map(|s| {
            now += s.wait;
            if let Action::Move { .. } = s.action {
                at = Some(s.action);
                return None;
            }
            Some((now, s.action, at))
        }).collect()
    }

    /// Checks the promises of simplify and returns the largest distance in pixels at the same moment
    fn compare(old: &Macro, new: &Macro) -> f64 {
        assert_eq!(old.duration(), new.duration());
        assert_eq!(others(old), others(new));
        let (a, b) = (track(old), track(new));
        let mut worst = 0f64;
        let mut j = 0;
        for (i, &(t, x, y)) in a.iter().enumerate() {
            // Newest kept move at the last moment this position is shown
            let until = a.get(i + 1).map_or(t, |n| n.0);
            if until == t && i + 1 < a.len() {
                continue;
            }
            while j + 1 < b.len() && b[j + 1].0 <= t {
                j += 1;
            }
            let p = (x, y);
            let here = (b[j].1, b[j].2);
            let error = if b[j].0 <= t { distance(p, here, here) } else { 0.0 };
            worst = worst.max(error);
            // Either within a pixel, or on the way to a move at most 8 ms later
            if error > 1.0 {
                let next = b[j + 1];
                assert!(next.0 - t <= 8000 && distance(p, here, (next.1, next.2)) <= 1.0, "{t}");
            }
        }
        worst
    }

    #[test]
    fn simplify_keeps_the_shape() {
        // One pixel every 1 ms in a straight line: about one move per 8 ms stays
        let line: Vec<_> = (0..=800).map(|i| (1, mv(i, 0))).collect();
        let mut m = mac(&line);
        simplify(&mut m);
        assert!((75..=115).contains(&m.steps.len()), "{}", m.steps.len());
        // A corner stays
        let mut m = mac(&[(1, mv(0, 0)), (1, mv(10, 0)), (1, mv(20, 0)), (1, mv(20, 10)), (1, mv(20, 20))]);
        simplify(&mut m);
        assert_eq!(track(&m), [(1000, 0, 0), (3000, 20, 0), (5000, 20, 20)]);
    }

    #[test]
    fn inserts() {
        let mut m = mac(&[(1, mv(0, 0)), (1, mv(9, 9))]);
        insert_click(&mut m, 1, 50, 60, L);
        insert_key(&mut m, 99, A);
        assert_eq!(kinds(&m), [Kind::Move { x: 50, y: 60 }, Kind::Click(L), Kind::Move { x: 9, y: 9 }, Kind::Tap(A)]);
        let r = rows(&m);
        assert_eq!((r[1].wait, r[1].length), (100_000, 50_000));
        set_wait(&mut m, &r[1..2], 7);
        assert_eq!(m.steps[3].wait, 7);
    }

    #[test]
    fn waiting_steps() {
        let picture = |n: u8| Picture::from(crate::screenshot::Screenshot::new(1, 1, vec![n; 3]));
        let mut m = mac(&[(1, btn(true)), (1, btn(false))]);
        insert_color(&mut m, 1, 5, 6, [1, 2, 3]);
        insert_picture(&mut m, 9, picture(7));
        insert_picture(&mut m, 9, picture(8));
        // A press and its release are not one line with a wait between them
        let r = rows(&m);
        assert_eq!(r.len(), 5);
        change_watches(&mut m, &r[..2], |w| (w.limit, w.go_on) = (5, true));
        let look = Look::Color { x: 5, y: 6, rgb: [1, 2, 3] };
        assert_eq!(m.steps[1].action, Action::Watch(Watch { look, limit: 5, go_on: true }));
        // Only the picture that is still used stays
        delete(&mut m, &r[3..4]);
        assert_eq!(m.pictures, [Arc::new(picture(8))]);
        assert!(matches!(m.steps[3].action, Action::Watch(Watch { look: Look::Picture(0), limit: 60, go_on: false })));
        let mut small = m.clone();
        simplify(&mut small);
        assert_eq!(small, m);
    }

    /// Run with: test --release -p engine speed -- --nocapture
    #[test]
    fn speed() {
        let many = random(100_000, &mut 3);
        let t = Instant::now();
        let n = rows(&many).len();
        println!("rows() on 100,000 steps: {:?}, {n} rows", t.elapsed());
        for n in [100_000, 1_000_000] {
            // The worst case: no time passes and the mouse goes one way
            for (name, m) in [("random", random(n, &mut 3)), ("no time", mac(&(0..n as i32).map(|i| (0, mv(i, 0))).collect::<Vec<_>>()))] {
                let mut small = m.clone();
                let t = Instant::now();
                simplify(&mut small);
                println!("simplify() on {n} steps, {name}: {:?}, {} left", t.elapsed(), small.steps.len());
            }
        }
    }
}
