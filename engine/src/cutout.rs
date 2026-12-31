//! Choosing which parts of a picture count, by clicking and rubbing parts away.
use crate::look::Picture;

const UNDO_LIMIT: usize = 100;

pub struct Cutout {
    pub picture: Picture,
    undo: Vec<Vec<bool>>,
    /// While the mouse button is down
    stroke: Option<Stroke>,
}

struct Stroke {
    last: (f32, f32),
    radius: f32,
    /// True brings parts back, false removes them
    keep: bool,
    reach: u8,
    /// A press that has not moved yet may still be a click
    moved: bool,
}

impl Cutout {
    pub fn new(picture: Picture) -> Cutout {
        Cutout { picture, undo: vec![], stroke: None }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn undo(&mut self) {
        self.stroke = None;
        if let Some(used) = self.undo.pop() {
            self.picture.used = used;
        }
    }

    /// Everything counts again
    pub fn reset(&mut self) {
        self.change(|p| p.used.fill(true));
    }

    /// Positions and the radius are in pixels of the picture
    pub fn press(&mut self, at: (f32, f32), radius: f32, keep: bool, reach: u8) {
        self.stroke = Some(Stroke { last: at, radius: radius.max(0.5), keep, reach, moved: false });
    }

    pub fn drag(&mut self, to: (f32, f32)) {
        let Some(mut s) = self.stroke.take() else { return };
        let far = (to.0 - s.last.0).hypot(to.1 - s.last.1);
        // Nobody holds the mouse perfectly still during a click
        if !s.moved && far < s.radius * 0.5 {
            self.stroke = Some(s);
            return;
        }
        if !s.moved {
            self.remember();
            s.moved = true;
        }
        let steps = (far / (s.radius * 0.5)).ceil().clamp(1.0, 10_000.0) as usize;
        for i in 0..=steps {
            let part = i as f32 / steps as f32;
            self.rub((s.last.0 + (to.0 - s.last.0) * part, s.last.1 + (to.1 - s.last.1) * part), s.radius, s.keep);
        }
        s.last = to;
        self.stroke = Some(s);
    }

    pub fn release(&mut self) {
        let Some(s) = self.stroke.take() else { return };
        let (width, height) = self.picture.shot.size();
        let (x, y) = (s.last.0.floor(), s.last.1.floor());
        if !s.moved && x >= 0.0 && y >= 0.0 && (x as usize) < width && (y as usize) < height {
            self.change(|p| fill(p, y as usize * width + x as usize, s.keep, s.reach, &mut vec![false; width * height]));
        } else if s.moved {
            self.forget_nothing();
        }
    }

    /// Removes everything that touches the border and looks like it does there
    pub fn remove_background(&mut self, reach: u8) {
        self.change(|p| {
            let (width, height) = p.shot.size();
            let mut seen = vec![false; width * height];
            for i in 0..width * height {
                let (x, y) = (i % width, i / width);
                if x == 0 || y == 0 || x + 1 == width || y + 1 == height {
                    fill(p, i, false, reach, &mut seen);
                }
            }
        });
    }

    fn rub(&mut self, at: (f32, f32), radius: f32, keep: bool) {
        let (width, height) = self.picture.shot.size();
        let range = |c: f32, size: usize| (c - radius).max(0.0) as usize..((c + radius).max(-1.0) + 1.0).min(size as f32) as usize;
        for y in range(at.1, height) {
            for x in range(at.0, width) {
                // To the middle of the pixel. The one under the mouse always counts.
                let middle = (x as f32 + 0.5 - at.0).hypot(y as f32 + 0.5 - at.1);
                if middle <= radius || (x as f32, y as f32) == (at.0.floor(), at.1.floor()) {
                    self.picture.used[y * width + x] = keep;
                }
            }
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Picture)) {
        self.remember();
        f(&mut self.picture);
        self.forget_nothing();
    }

    /// Undo must always change something
    fn forget_nothing(&mut self) {
        if self.undo.last() == Some(&self.picture.used) {
            self.undo.pop();
        }
    }

    fn remember(&mut self) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(self.picture.used.clone());
    }
}

/// Changes the pixels that hang together with this one and have about the same color.
/// Goes on through ones that are already changed, so a second try with a larger range gets further.
fn fill(p: &mut Picture, from: usize, keep: bool, reach: u8, seen: &mut [bool]) {
    if std::mem::replace(&mut seen[from], true) {
        return;
    }
    let (width, height) = p.shot.size();
    let color = p.shot.rgb_at(from);
    let mut open = vec![from];
    while let Some(i) = open.pop() {
        p.used[i] = keep;
        let (x, y) = (i % width, i / width);
        let next = [(x > 0).then(|| i - 1), (x + 1 < width).then(|| i + 1), (y > 0).then(|| i - width), (y + 1 < height).then(|| i + width)];
        for i in next.into_iter().flatten() {
            if !seen[i] && crate::look::difference(p.shot.rgb_at(i), color) <= reach {
                seen[i] = true;
                open.push(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{look::Finder, screenshot::Screenshot};

    /// A white sign with a dark line around it on some ground, 40 by 40
    fn sign(ground: impl Fn(usize, usize) -> [u8; 3]) -> Screenshot {
        let pixels = (0..1600).flat_map(|i| {
            let (x, y): (usize, usize) = (i % 40, i / 40);
            let far = x.abs_diff(20).max(y.abs_diff(20));
            // The outermost line is half see-through, as games draw smooth edges
            if far <= 5 || (far <= 7 && x == 20) { [255; 3] } else if far <= 9 { [0; 3] } else if far == 10 { ground(x, y).map(|c| c / 2) } else { ground(x, y) }
        });
        Screenshot::new(40, 40, pixels.collect())
    }

    #[test]
    fn found_on_any_ground_once_the_ground_is_removed() {
        let bricks = |x: usize, y: usize| if (x / 6 + y / 4) % 2 == 0 { [180, 60, 40] } else { [90, 200, 120] };
        let mut cut = Cutout::new(sign(|_, _| [16, 17, 20]).into());
        let find = |cut: &Cutout, on: &Screenshot| Finder::new(&cut.picture).and_then(|f| f.find(on, || false));
        assert_eq!(find(&cut, &sign(bricks)), None);
        cut.remove_background(8);
        assert_eq!(cut.picture.used.iter().filter(|u| **u).count(), 21 * 21);
        assert_eq!(find(&cut, &sign(bricks)), Some((0, 0)));
        // The ground alone, and a sign without its white part
        assert_eq!(find(&cut, &Screenshot::new(40, 40, (0..1600).flat_map(|i| bricks(i % 40, i / 40)).collect())), None);
        // One color is enough if what is around it was removed
        let press = |cut: &mut Cutout, part| {
            cut.press(part, 1.0, false, 16);
            cut.release();
        };
        press(&mut cut, (11.5, 11.5));
        assert_eq!(find(&cut, &sign(bricks)), Some((0, 0)));
        assert_eq!(find(&cut, &Screenshot::new(60, 60, vec![255; 10800])), None);
        press(&mut cut, (20.5, 20.5));
        assert!(Finder::new(&cut.picture).is_none());
        (0..3).for_each(|_| cut.undo());
        assert!(!cut.can_undo() && cut.picture.used.iter().all(|u| *u));
    }

    #[test]
    fn rubbing() {
        let mut cut = Cutout::new(sign(|_, _| [16, 17, 20]).into());
        let used = |c: &Cutout| c.picture.used.iter().filter(|u| **u).count();
        // Starts and ends outside, one pixel high
        cut.press((-5.0, 3.5), 0.5, false, 8);
        cut.drag((60.0, 3.5));
        cut.release();
        assert_eq!(used(&cut), 1600 - 40);
        cut.press((10.5, 3.5), 3.0, true, 8);
        cut.drag((20.5, 3.5));
        cut.drag((30.5, 3.5));
        cut.release();
        assert!((1580..1590).contains(&used(&cut)));
        // One that changes nothing is none
        cut.press((10.5, 3.5), 3.0, true, 8);
        cut.drag((30.5, 3.5));
        cut.release();
        // One stroke is one undo
        cut.undo();
        assert_eq!(used(&cut), 1560);
        // Clicks next to the picture do nothing
        for at in [(-1.0, 5.0), (40.0, 5.0), (5.0, 40.0)] {
            cut.press(at, 1.0, false, 8);
            cut.release();
        }
        assert_eq!(used(&cut), 1560);
        cut.reset();
        assert_eq!(used(&cut), 1600);
        // The outermost line of the sign needs a larger range, also when the ground is gone already
        cut.remove_background(8);
        assert_eq!(used(&cut), 21 * 21);
        cut.remove_background(12);
        assert_eq!(used(&cut), 19 * 19);
    }
}
