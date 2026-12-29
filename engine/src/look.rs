//! Finds a color or a small picture in a picture of the screen.
use crate::screenshot::Screenshot;
use std::{cell::Cell, io, thread};

/// Largest difference in red, green or blue that still counts as the same color
const CLOSE: u8 = 32;
/// Pixels that stand out at least this much from the main color are the drawing, the rest is background.
/// With this much between two neighbors there is an edge.
const STANDS_OUT: u8 = 48;
/// Plain shapes are often see-through buttons, whose color changes a bit with what is behind them
const SEE_THROUGH: u8 = 44;
/// This many percent of the pixels must be right, unless the user picks another number
const LIKE: u8 = 85;
/// Games draw the same thing a bit smaller or larger, so these sizes are tried too
const SIZES: [f32; 6] = [0.96, 1.04, 0.92, 1.08, 0.88, 1.12];

pub(crate) fn difference(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]))
}

pub fn same_color(a: [u8; 3], b: [u8; 3]) -> bool {
    difference(a, b) <= CLOSE / 2
}

/// What a macro looks for
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub shot: Screenshot,
    /// For every pixel: false if the user removed it, so it may look like anything
    pub used: Vec<bool>,
    /// Percent that must be the same
    pub like: u8,
    /// The macro clicks it once it is found
    pub click: bool,
}

impl From<Screenshot> for Picture {
    fn from(shot: Screenshot) -> Picture {
        Picture { used: vec![true; shot.size().0 * shot.size().1], shot, like: LIKE, click: false }
    }
}

impl Picture {
    /// Red, green, blue and 255, or 0 for a removed pixel
    pub fn rgba(&self) -> Vec<u8> {
        self.shot.pixels().chunks_exact(3).zip(&self.used).flat_map(|(p, used)| [p[0], p[1], p[2], if *used { 255 } else { 0 }]).collect()
    }

    /// A PNG file. Removed pixels are see-through but keep their color, so they can be brought back.
    pub(crate) fn encode(&self) -> io::Result<Vec<u8>> {
        if self.used.iter().all(|u| *u) {
            return self.shot.encode();
        }
        let mut file = Vec::new();
        let mut png = png::Encoder::new(&mut file, self.shot.size().0 as u32, self.shot.size().1 as u32);
        png.set_color(png::ColorType::Rgba);
        png.write_header()?.write_image_data(&self.rgba())?;
        Ok(file)
    }

    /// Reads what encode wrote
    pub(crate) fn decode(file: &[u8]) -> Option<Picture> {
        let mut reader = png::Decoder::new(io::Cursor::new(file)).read_info().ok()?;
        let (width, height) = reader.info().size();
        let bytes = match reader.output_color_type() {
            (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
            (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
            _ => return None,
        };
        // Larger than any set of screens, so the file is damaged
        if width as u64 * height as u64 > 100_000_000 {
            return None;
        }
        let mut data = vec![0; width as usize * height as usize * bytes];
        reader.next_frame(&mut data).ok()?;
        if bytes == 3 {
            return Some(Screenshot::new(width, height, data).into());
        }
        let used = data.chunks_exact(4).map(|p| p[3] != 0).collect();
        let pixels = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        Some(Picture { used, ..Screenshot::new(width, height, pixels).into() })
    }

    /// Where to click it: the used pixel nearest to the middle of all used ones
    fn middle(&self) -> (usize, usize) {
        let width = self.shot.size().0;
        let used = || (0..self.used.len()).filter(|&i| self.used[i]).map(|i| (i % width, i / width));
        let n = used().count().max(1);
        let (x, y) = used().fold((0, 0), |sum, at| (sum.0 + at.0, sum.1 + at.1));
        let (x, y) = (x / n, y / n);
        used().min_by_key(|at| at.0.abs_diff(x).pow(2) + at.1.abs_diff(y).pow(2)).unwrap_or((x, y))
    }

    fn resized(&self, factor: f32) -> Picture {
        let (width, height) = self.shot.size();
        let new = |size: usize| ((size as f32 * factor).round() as usize).max(1);
        // The two old pixels around the new one, and how much of the second
        let around = |at: usize, old: usize, new: usize| {
            let at = ((at as f32 + 0.5) * old as f32 / new as f32 - 0.5).clamp(0.0, (old - 1) as f32);
            (at as usize, (at as usize + 1).min(old - 1), at.fract())
        };
        let (mut pixels, mut used) = (Vec::new(), Vec::new());
        for y in 0..new(height) {
            let (top, bottom, down) = around(y, height, new(height));
            for x in 0..new(width) {
                let (left, right, across) = around(x, width, new(width));
                let mix = |a: f32, b: f32, part: f32| a + (b - a) * part;
                let c = |x, y| self.shot.rgb(x, y).map(|c| c as f32);
                let (a, b, c, d) = (c(left, top), c(right, top), c(left, bottom), c(right, bottom));
                pixels.extend([0, 1, 2].map(|i| mix(mix(a[i], b[i], across), mix(c[i], d[i], across), down).round() as u8));
                used.push([(left, top), (right, top), (left, bottom), (right, bottom)].iter().all(|(x, y)| self.used[y * width + x]));
            }
        }
        Picture { shot: Screenshot::new(new(width) as u32, new(height) as u32, pixels), used, ..*self }
    }
}

/// One pixel of the picture: right, down, color, and how different it may be
type Dot = (usize, usize, [u8; 3], u8);

/// A picture that is ready to be searched for
pub struct Finder {
    width: usize,
    height: usize,
    /// Edges, drawing and background. Checked apart, or an empty button would pass for one with a small text on it.
    /// Edges come first, because a plain part of the screen fails there at once.
    groups: [Vec<Dot>; 3],
    /// Only for a plain shape: places around it, which must not have its color
    around: Vec<Dot>,
    /// Percent that may be different
    misses: usize,
    /// Where to click, from the top left corner
    middle: (usize, usize),
    /// The same at other sizes
    others: Vec<Finder>,
    /// The size that was found last, 0 is this one
    last: Cell<usize>,
    /// The other size whose turn it is
    turn: Cell<usize>,
}

impl Finder {
    /// None if the picture is almost one plain color, because then it would be found everywhere
    pub fn new(picture: &Picture) -> Option<Finder> {
        Finder::make(picture, false)
    }

    /// soft is for a picture at another size, whose edges are up to half a pixel off
    fn make(picture: &Picture, soft: bool) -> Option<Finder> {
        // The rim next to removed parts is mixed with what was behind it, so it only counts if the rest is not enough
        let (shot, inner) = (&picture.shot, without_rim(picture));
        let main = main_color(shot, &picture.used)?;
        let finder = Finder::with(shot, &without_blend(picture, &inner, main), soft)
            .or_else(|| Finder::shape(picture, &inner, main))
            .or_else(|| Finder::with(shot, &inner, soft))
            .or_else(|| Finder::with(shot, &picture.used, soft))?;
        Some(Finder { misses: 100 - picture.like.clamp(1, 100) as usize, middle: picture.middle(), ..finder })
    }

    /// Also finds it a bit smaller or larger
    pub fn with_sizes(picture: &Picture) -> Option<Finder> {
        let others = || SIZES.iter().filter_map(|&size| Finder::make(&picture.resized(size), true)).collect();
        Finder::new(picture).map(|f| Finder { others: others(), ..f })
    }

    /// Where to click it. Tries its own size, the last one that fit and two others, so all had a turn after a few looks.
    pub fn spot(&self, screen: &Screenshot, stop: impl Fn() -> bool + Sync) -> Option<(usize, usize)> {
        let turn = self.turn.get();
        self.turn.set(turn + 2);
        let mut sizes = vec![self.last.get(), 0];
        sizes.extend((turn..turn + 2).filter_map(|t| t.checked_rem(self.others.len())).map(|i| i + 1));
        for (i, &size) in sizes.iter().enumerate() {
            let finder = if size == 0 { self } else { &self.others[size - 1] };
            if !sizes[..i].contains(&size) && let Some((x, y)) = finder.find(screen, &stop) {
                self.last.set(size);
                return Some((x + finder.middle.0, y + finder.middle.1));
            }
        }
        None
    }

    fn with(p: &Screenshot, used: &[bool], soft: bool) -> Option<Finder> {
        let (width, height) = p.size();
        // Half of the way to the most different neighbor
        let slack = |x: usize, y: usize| {
            let near = |c: usize, size: usize| c.saturating_sub(1)..(c + 2).min(size);
            let most = near(y, height).flat_map(|y| near(x, width).map(move |x| (x, y))).map(|(nx, ny)| difference(p.rgb(nx, ny), p.rgb(x, y))).max();
            CLOSE + if soft { most.unwrap_or(0) / 2 } else { 0 }
        };
        let dots = || (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).filter(|&(x, y)| used[y * width + x]).map(|(x, y)| (x, y, p.rgb(x, y), slack(x, y)));
        let main = main_color(p, used)?;
        let (drawing, background): (Vec<Dot>, Vec<Dot>) = dots().partition(|d| difference(d.2, main) > STANDS_OUT);
        let edge = |&(x, y, c, _): &Dot| {
            let differs = |x: usize, y: usize| x < width && y < height && used[y * width + x] && difference(c, p.rgb(x, y)) > STANDS_OUT;
            differs(x + 1, y) || differs(x, y + 1)
        };
        let edges: Vec<Dot> = dots().filter(edge).collect();
        // Soft pictures have few edges, then the drawing alone has to do
        let edges = if edges.len() >= 16 { edges } else { vec![] };
        (drawing.len() >= 16).then(|| Finder {
            width, height, groups: [edges, drawing, background].map(scatter), around: vec![],
            misses: 0, middle: (0, 0), others: vec![], last: Cell::new(0), turn: Cell::new(0),
        })
    }

    /// For a shape in one color: that color inside, and any other color around it
    fn shape(p: &Picture, inner: &[bool], main: [u8; 3]) -> Option<Finder> {
        let (width, height) = p.shot.size();
        let places = |ok: &dyn Fn(usize) -> bool| -> Vec<(usize, usize)> {
            (0..p.used.len()).filter(|&i| ok(i)).map(|i| (i % width, i / width)).collect()
        };
        let inside = places(&|i| inner[i] && difference(p.shot.rgb_at(i), main) <= CLOSE);
        // Not right next to it, where the colors blend
        let around = places(&|i| !p.used[i] && !nearby(i, 1, (width, height)).any(|n| p.used[n]) && nearby(i, 4, (width, height)).any(|n| p.used[n]));
        let around: Vec<Dot> = around.into_iter().map(|(x, y)| (x, y, main, STANDS_OUT)).collect();
        let inside: Vec<Dot> = inside.into_iter().map(|(x, y)| (x, y, p.shot.rgb(x, y), SEE_THROUGH)).collect();
        (inside.len() >= 16 && around.len() >= 16).then(|| Finder {
            width, height, groups: [vec![], vec![], scatter(inside)], around: scatter(around),
            misses: 0, middle: (0, 0), others: vec![], last: Cell::new(0), turn: Cell::new(0),
        })
    }

    /// Where its top left corner is. Gives up when stop says so.
    pub fn find(&self, screen: &Screenshot, stop: impl Fn() -> bool + Sync) -> Option<(usize, usize)> {
        let (width, height) = screen.size();
        let (right, down) = (width.checked_sub(self.width)?, height.checked_sub(self.height)?);
        let groups = self.groups.each_ref().map(|dots| dots.iter().map(|&(x, y, c, slack)| (y * width + x, c, slack)).collect::<Vec<_>>());
        let around: Vec<_> = self.around.iter().map(|&(x, y, c, slack)| (y * width + x, c, slack)).collect();
        let (groups, around, stop, misses) = (&groups, &around, &stop, self.misses);
        // A look at a few places of both first, or plain parts of the screen take long
        let both: Vec<_> = around.iter().map(|d| (d, false)).zip(groups[2].iter().map(|d| (d, true))).take(24).collect();
        let both = &both;
        let quick = move |at: usize| {
            let mut wrong = [0; 2];
            both.iter().all(|&(a, b)| [a, b].iter().all(|&(&(step, c, slack), same)| {
                wrong[same as usize] += ((difference(screen.rgb_at(at + step), c) > slack) == same) as usize;
                wrong[same as usize] * 100 <= 24 * (misses + 20)
            }))
        };
        let search = move |rows: std::ops::Range<usize>| {
            rows.take_while(|_| !stop())
                .flat_map(|y| (0..=right).map(move |x| (x, y)))
                .find(|&(x, y)| quick(y * width + x) && groups.iter().all(|dots| fits(screen, y * width + x, dots, misses, true)) && fits(screen, y * width + x, around, misses, false) && sharp(screen, y * width + x, &groups[0]))
        };
        // Four at once, each a part of the rows
        let part = (down + 1).div_ceil(4);
        thread::scope(|s| {
            let parts: Vec<_> = (0..=down).step_by(part).map(|y| s.spawn(move || search(y..(y + part).min(down + 1)))).collect();
            parts.into_iter().map(|p| p.join().unwrap()).fold(None, Option::or)
        })
    }
}

/// The places at most this far from i, i too
fn nearby(i: usize, far: usize, (width, height): (usize, usize)) -> impl Iterator<Item = usize> {
    let range = move |c: usize, size: usize| c.saturating_sub(far)..(c + far + 1).min(size);
    range(i / width, height).flat_map(move |y| range(i % width, width).map(move |x| y * width + x))
}

/// The color most of the used pixels have
fn main_color(p: &Screenshot, used: &[bool]) -> Option<[u8; 3]> {
    let group = |c: [u8; 3]| (c[0] as usize >> 4) << 8 | (c[1] as usize >> 4) << 4 | c[2] as usize >> 4;
    let mut sums = vec![[0u64; 4]; 4096];
    for c in (0..used.len()).filter(|&i| used[i]).map(|i| p.rgb_at(i)) {
        let sum = &mut sums[group(c)];
        (0..3).for_each(|i| sum[i] += c[i] as u64);
        sum[3] += 1;
    }
    let most = sums.iter().max_by_key(|s| s[3])?;
    Some([0, 1, 2].map(|i| (most[i] / most[3].max(1)) as u8))
}

/// Also leaves out what is left of the removed ground: close to it, and with a color between that and the main one
fn without_blend(p: &Picture, inner: &[bool], main: [u8; 3]) -> Vec<bool> {
    let size = p.shot.size();
    let between = |c: [u8; 3], ground: [u8; 3]| (0..3).all(|i| {
        (ground[i].min(main[i]).saturating_sub(16)..=ground[i].max(main[i]).saturating_add(16)).contains(&c[i])
    });
    let blend = |i: usize| {
        let c = p.shot.rgb_at(i);
        difference(c, main) > CLOSE && nearby(i, 2, size).any(|n| !p.used[n] && between(c, p.shot.rgb_at(n)))
    };
    (0..inner.len()).map(|i| inner[i] && !blend(i)).collect()
}

/// Leaves out pixels that have a removed one next to them, except where that is all there is, as in thin letters
fn without_rim(p: &Picture) -> Vec<bool> {
    let near = |i| nearby(i, 1, p.shot.size());
    let inner: Vec<bool> = (0..p.used.len()).map(|i| near(i).all(|n| p.used[n])).collect();
    (0..p.used.len()).map(|i| inner[i] || p.used[i] && !near(i).any(|n| inner[n])).collect()
}

fn fits(screen: &Screenshot, at: usize, dots: &[(usize, [u8; 3], u8)], allowed: usize, same: bool) -> bool {
    let mut misses = 0;
    for (i, &(step, color, slack)) in dots.iter().enumerate() {
        if (difference(screen.rgb_at(at + step), color) > slack) == same {
            misses += 1;
            // Clearly wrong, which nearly every place is after a few pixels
            if misses > 4 + i * allowed / 100 {
                return false;
            }
        }
    }
    misses * 100 <= dots.len() * allowed
}

/// With room for soft edges, plain gray would pass for thin black and white lines. So most edges must be there on the screen too,
/// at least a third as strong. Dots without that room always pass.
fn sharp(screen: &Screenshot, at: usize, edges: &[(usize, [u8; 3], u8)]) -> bool {
    let (width, height) = screen.size();
    let found = edges.iter().filter(|&&(step, _, slack)| {
        let (x, y) = ((at + step) % width, (at + step) / width);
        let near = |c: usize, size: usize| c.saturating_sub(1)..(c + 2).min(size);
        let needed = (slack - CLOSE) as u32 * 2 / 3;
        near(y, height).any(|ny| near(x, width).any(|nx| difference(screen.rgb(nx, ny), screen.rgb(x, y)) as u32 >= needed))
    });
    found.count() * 3 >= edges.len() * 2
}

/// Mixes the order, so the first few already come from all over the picture
fn scatter(dots: Vec<Dot>) -> Vec<Dot> {
    let n = dots.len();
    let gcd = |mut a: usize, mut b: usize| {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    // Steps of 0.618 of the list spread out best, and reach everything if they share no divisor with it
    let step = (n * 618 / 1000..).find(|&s| gcd(s, n) == 1).unwrap_or(1);
    (0..n).map(|i| dots[i * step % n]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: &mut u32) -> u8 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (*seed >> 24) as u8
    }
    fn image(w: usize, h: usize, mut color: impl FnMut(usize, usize) -> [u8; 3]) -> Screenshot {
        let pixels = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| color(x, y)).collect();
        Screenshot::new(w as u32, h as u32, pixels)
    }

    #[test]
    fn finds_it_with_small_changes_only() {
        let mut seed = 1;
        let screen = image(300, 200, |_, _| [noise(&mut seed), noise(&mut seed), noise(&mut seed)]);
        for (x, y, w, h) in [(0, 0, 8, 8), (292, 192, 8, 8), (120, 77, 60, 31), (0, 0, 300, 200)] {
            let finder = Finder::new(&screen.crop(x, y, w, h).into()).unwrap();
            assert_eq!(finder.find(&screen, || false), Some((x, y)));
        }
        let part = screen.crop(50, 60, 40, 20);
        let finder = Finder::new(&part.clone().into()).unwrap();
        // A bit lighter, and one in ten pixels wrong
        let mut n = 0;
        let changed = image(300, 200, |x, y| {
            n += 1;
            if n % 10 == 0 { [0; 3] } else { screen.rgb(x, y).map(|c| c.saturating_add(20)) }
        });
        assert_eq!(finder.find(&changed, || false), Some((50, 60)));
        // Too different, and too small to hold it
        assert_eq!(finder.find(&image(300, 200, |x, y| screen.rgb(x, y).map(|c| c ^ 0x60)), || false), None);
        assert_eq!(finder.find(&screen.crop(50, 60, 39, 20), || false), None);
    }

    #[test]
    fn an_empty_button_is_not_the_button() {
        // Thin letters on a plain button, about 4% of it
        let letters = |x: usize, y: usize| (20..60).contains(&x) && x % 8 == 0 && (10..30).contains(&y);
        let button = image(80, 40, |x, y| if letters(x, y) { [240; 3] } else { [40, 40, 60] });
        let other = image(80, 40, |x, y| if letters(x + 4, y) { [240; 3] } else { [40, 40, 60] });
        let finder = Finder::new(&button.clone().into()).unwrap();
        assert_eq!(finder.find(&button, || false), Some((0, 0)));
        assert_eq!(finder.find(&image(400, 300, |_, _| [40, 40, 60]), || false), None);
        assert_eq!(finder.find(&other, || false), None);
        let sizes = Finder::with_sizes(&button.clone().into()).unwrap();
        assert!((0..3).all(|_| sizes.spot(&image(400, 300, |_, _| [40, 40, 60]), || false).is_none()));
        // The letters alone, on another background
        assert_eq!(finder.find(&image(80, 40, |x, y| if letters(x, y) { [240; 3] } else { [200, 40, 60] }), || false), None);
        // Picked a bit too wide, so most of the drawing is what is around the button
        let wide = |text: bool| image(88, 48, |x, y| {
            let on = (4..84).contains(&x) && (4..44).contains(&y);
            if !on || text && letters(x - 4, y - 4) { [240; 3] } else { [40, 40, 60] }
        });
        let finder = Finder::new(&wide(true).into()).unwrap();
        assert_eq!(finder.find(&wide(true), || false), Some((0, 0)));
        assert_eq!(finder.find(&wide(false), || false), None);
        assert!(Finder::new(&image(50, 50, |x, _| [100 + x as u8 / 2; 3]).into()).is_none());
    }

    #[test]
    fn other_sizes_and_similarity() {
        // A white cross with a dark line around it, drawn at any size
        let sign = |size: f32, left: f32, top: f32| image(300, 200, |x, y| {
            let (x, y) = (((x as f32 + 0.5 - left) / size - 30.0).abs(), ((y as f32 + 0.5 - top) / size - 30.0).abs());
            let far = (x.max(y) - 22.0).max(x.min(y) - 6.0) * size;
            // Smooth from white to dark to ground, as games draw it
            let mix = |a: f32, b: f32, part: f32| a + (b - a) * part.clamp(0.0, 1.0);
            [mix(mix(250.0, 0.0, far + 0.5), 90.0, far - 5.0 * size + 0.5) as u8, mix(mix(250.0, 0.0, far + 0.5), 140.0, far - 5.0 * size + 0.5) as u8, mix(250.0, 0.0, far + 0.5) as u8]
        });
        let picture: Picture = sign(1.0, 100.0, 50.0).crop(100, 50, 60, 60).into();
        let looks = |p: &Picture, on: &Screenshot| {
            let f = Finder::with_sizes(p).unwrap();
            (0..3).find_map(|_| f.spot(on, || false))
        };
        for size in [0.88, 0.9, 0.93, 0.97, 1.0, 1.02, 1.05, 1.07, 1.1, 1.13] {
            let (x, y) = looks(&picture, &sign(size, 137.0, 61.0)).unwrap_or_else(|| panic!("not found at {size}"));
            // The middle of the cross
            assert!(x.abs_diff((137.0 + 30.0 * size) as usize) <= 2 && y.abs_diff((61.0 + 30.0 * size) as usize) <= 2, "{size}: {x}, {y}");
        }
        assert_eq!(looks(&picture, &sign(1.5, 137.0, 61.0)), None);
        assert_eq!(looks(&picture, &sign(0.5, 137.0, 61.0)), None);

        // Thin black and white lines on removed ground are not found on plain gray
        let ground = [90, 140, 0];
        let shot = image(60, 40, |x, y| match x % 5 {
            _ if !(8..32).contains(&y) => ground,
            0 | 1 => [250; 3],
            2 | 3 => [0; 3],
            _ => ground,
        });
        let used = (0..60 * 40).map(|i| shot.rgb_at(i) != ground).collect();
        let lines = Picture { used, ..shot.into() };
        for gray in (60..200).step_by(10) {
            assert_eq!(looks(&lines, &image(200, 120, |_, _| [gray; 3])), None, "gray {gray}");
            let mut seed = 7;
            assert_eq!(looks(&lines, &image(200, 120, |_, _| [gray - 20 + noise(&mut seed) % 40; 3])), None, "stone {gray}");
        }

        // A quarter of it is covered
        let whole = sign(1.0, 100.0, 50.0);
        let covered = image(300, 200, |x, y| if x > 130 && y > 80 { [200, 30, 30] } else { whole.rgb(x, y) });
        assert_eq!(looks(&picture, &covered), None);
        assert!(looks(&Picture { like: 60, ..picture.clone() }, &covered).is_some());
        assert_eq!(looks(&Picture { like: 60, ..picture }, &image(300, 200, |_, _| [90, 140, 0])), None);
    }

    #[test]
    fn a_plain_see_through_shape_on_other_grounds() {
        // A light plus, 85% solid, with a soft edge
        let sign = |ground: [u8; 3], left: usize, top: usize| image(200, 120, |x, y| {
            let (x, y) = (x as f32 - left as f32 - 24.5, y as f32 - top as f32 - 24.5);
            let far = (x.abs().max(y.abs()) - 20.0).max(x.abs().min(y.abs()) - 7.0);
            let part = (0.5 - far).clamp(0.0, 1.0) * 0.85;
            ground.map(|g| (g as f32 + (245.0 - g as f32) * part) as u8)
        });
        let yellow = [190, 155, 35];
        let shot = sign(yellow, 60, 30).crop(60, 30, 50, 50);
        // The soft edge is still there, as after removing the background
        let used = (0..2500).map(|i| difference(shot.rgb_at(i), yellow) > 8).collect();
        let f = Finder::with_sizes(&Picture { used, ..shot.into() }).unwrap();
        for ground in [yellow, [70, 60, 10], [35, 15, 8], [90, 140, 200], [120; 3]] {
            let (x, y) = f.spot(&sign(ground, 90, 50), || false).unwrap_or_else(|| panic!("not found on {ground:?}"));
            assert!(x.abs_diff(114) <= 4 && y.abs_diff(74) <= 4, "{ground:?}: {x}, {y}");
            assert!((0..3).all(|_| f.spot(&image(200, 120, |_, _| ground), || false).is_none()));
        }
        // Plain light ground, and a light box of the same size
        assert!((0..3).all(|_| f.spot(&image(200, 120, |_, _| [235, 230, 215]), || false).is_none()));
        let square = image(200, 120, |x, y| if (70..120).contains(&x) && (30..80).contains(&y) { [235, 230, 215] } else { [40; 3] });
        assert!((0..3).all(|_| f.spot(&square, || false).is_none()));
    }

    #[test]
    fn thin_letters_next_to_an_icon_count() {
        // A checkered icon with thin lines beside it, on removed ground
        let sign = |shift: usize| image(80, 30, |x, y| match x {
            0..30 => if (x / 5 + y / 5) % 2 == 0 { [250; 3] } else { [20; 3] },
            _ if (x + shift) % 8 == 0 && y > 4 => [250; 3],
            _ => [20, 90, 20],
        });
        let shot = sign(0);
        let used = (0..80 * 30).map(|i| shot.rgb_at(i) != [20, 90, 20]).collect();
        let finder = Finder::new(&Picture { used, ..shot.into() }).unwrap();
        assert_eq!(finder.find(&sign(0), || false), Some((0, 0)));
        assert_eq!(finder.find(&sign(3), || false), None);
    }

    #[test]
    fn colors() {
        assert!(same_color([100, 100, 100], [116, 84, 100]));
        assert!(!same_color([100, 100, 100], [117, 100, 100]));
    }

    /// Run with: test --release -p engine speed -- --nocapture
    #[test]
    fn speed() {
        let mut seed = 5;
        let noisy = image(1920, 1080, |_, _| [noise(&mut seed), noise(&mut seed), noise(&mut seed)]);
        let plain = image(1920, 1080, |_, _| [40, 40, 60]);
        let button = image(80, 40, |x, y| if x % 8 == 0 && y > 9 { [240; 3] } else { [40, 40, 60] });
        let white = image(1920, 1080, |_, _| [240; 3]);
        for (name, screen) in [("noisy", &noisy), ("plain", &plain), ("white", &white)] {
            let t = std::time::Instant::now();
            assert_eq!(Finder::new(&button.clone().into()).unwrap().find(screen, || false), None);
            println!("search a {name} 1920 x 1080 screen: {:?}", t.elapsed());
        }
    }
}
