//! Finds a color or a small picture in a picture of the screen.
use crate::screenshot::Screenshot;
use std::{cell::{Cell, OnceCell}, io, thread};

/// Largest difference in red, green or blue that still counts as the same color
const CLOSE: u8 = 32;
/// Pixels that stand out at least this much from the main color are the drawing, the rest is background.
/// With this much between two neighbors there is an edge.
const STANDS_OUT: u8 = 48;
/// Plain shapes are often see-through buttons, whose color changes a bit with what is behind them
const SEE_THROUGH: u8 = 44;
/// This many percent of the pixels must be right, unless the user picks another number
const LIKE: u8 = 85;
/// Games draw the same thing a bit smaller or larger, so sizes up to this much different are tried too
const OTHER_SIZES: f32 = 0.12;

/// Pixels on each side of a part that is checked on its own, about a letter or two
const PART: usize = 16;
/// Percent of the drawing in one part that may be different
const PART_MISSES: usize = 30;

/// Larger pictures are made smaller, but not below this many pixels, before other sizes of them are tried
const LARGE: usize = 200;
/// The same for the shorter side
const THIN: usize = 60;

/// Rough ones first, so most are found after a few looks, and then those in between. Close enough together that a picture in between is at most about half a pixel off, up to 100 pixels.
fn sizes(width: usize, height: usize) -> Vec<f32> {
    let step = (1.0 / width.max(height).max(1) as f32).clamp(0.01, 0.04);
    let steps = (OTHER_SIZES / step).round() as usize;
    let up_to = |steps: usize| (1..=steps).flat_map(move |i| [-1.0, 1.0].map(|way| 1.0 + way * OTHER_SIZES * i as f32 / steps as f32));
    let mut all: Vec<f32> = up_to(3).collect();
    for size in up_to(steps) {
        if all.iter().all(|s| (s - size).abs() > 0.001) {
            all.push(size);
        }
    }
    all
}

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

    /// Much smaller. Only parts of which nothing was removed count.
    fn shrunk(&self, by: f32) -> Picture {
        let shot = self.shot.shrunk(by);
        let (width, height) = shot.size();
        let removed = Screenshot::new(self.shot.size().0 as u32, self.shot.size().1 as u32, self.used.iter().flat_map(|u| [if *u { 0 } else { 255 }; 3]).collect()).shrunk(by);
        Picture { used: (0..width * height).map(|i| removed.rgb_at(i)[0] == 0).collect(), shot, ..*self }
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
    /// Made from a picture at another size
    soft: bool,
    /// Percent that may be different
    misses: usize,
    /// Where to click, from the top left corner
    middle: (usize, usize),
    /// The same at other sizes, made when they are first needed because that takes long for a large picture
    others: Vec<(f32, OnceCell<Option<Finder>>)>,
    /// What they are made from
    source: Option<Picture>,
    /// Other sizes of a large picture are looked for in a screen that is this many times smaller, or it takes too long
    shrink: usize,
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
        let whole = picture.used.iter().all(|u| *u);
        let (shot, inner) = (&picture.shot, if whole { picture.used.clone() } else { without_rim(picture) });
        let main = main_color(shot, &picture.used)?;
        let clean = if whole { inner.clone() } else { without_blend(picture, &inner, main) };
        let finder = Finder::with(shot, &clean, soft)
            .or_else(|| Finder::shape(picture, &inner, main))
            .or_else(|| Finder::with(shot, &inner, soft))
            .or_else(|| Finder::with(shot, &picture.used, soft))?;
        Some(Finder { soft, misses: 100 - picture.like.clamp(1, 100) as usize, middle: picture.middle(), ..finder })
    }

    /// Also finds it a bit smaller or larger
    pub fn with_sizes(picture: &Picture) -> Option<Finder> {
        let (width, height) = picture.shot.size();
        let finder = Finder::new(picture)?;
        // Text and thin lines must still be there in the smaller one, above all if they are all that counts
        let large = if picture.used.iter().all(|u| *u) { LARGE } else { LARGE * 5 / 3 };
        let mut shrink = (width.max(height) / large).min(width.min(height) / THIN).max(1);
        while shrink > 1 && Finder::make(&picture.shrunk(shrink as f32), true).is_none() {
            shrink -= 1;
        }
        let others = sizes(width / shrink, height / shrink).into_iter().map(|size| (size, OnceCell::new())).collect();
        Some(Finder { others, shrink, source: Some(picture.clone()), ..finder })
    }

    /// 0 is its own size
    fn sized(&self, size: usize) -> Option<&Finder> {
        if size == 0 {
            return Some(self);
        }
        let (factor, finder) = &self.others[size - 1];
        finder.get_or_init(|| {
            let source = self.source.as_ref()?;
            let picture = if self.shrink > 1 { source.shrunk(self.shrink as f32 / factor) } else { source.resized(*factor) };
            Finder::make(&picture, true)
        }).as_ref()
    }

    /// Where to click it. Tries its own size, the last one that fit and some others, so all had a turn after a few looks.
    pub fn spot(&self, screen: &Screenshot, stop: impl Fn() -> bool + Sync) -> Option<(usize, usize)> {
        let turn = self.turn.get();
        // In a smaller screen they take less time
        let more = 2 * self.shrink.min(4);
        self.turn.set(turn + more);
        let small = OnceCell::new();
        let mut sizes = vec![self.last.get(), 0];
        sizes.extend((turn..turn + more).filter_map(|t| t.checked_rem(self.others.len())).map(|i| i + 1));
        for (i, &size) in sizes.iter().enumerate() {
            if sizes[..i].contains(&size) || stop() {
                continue;
            }
            let by = if size == 0 { 1 } else { self.shrink };
            let screen = if by == 1 { screen } else { small.get_or_init(|| screen.shrunk(by as f32)) };
            if let Some(finder) = self.sized(size) && let Some((x, y)) = finder.find(screen, &stop) {
                self.last.set(size);
                return Some(((x + finder.middle.0) * by + by / 2, (y + finder.middle.1) * by + by / 2));
            }
        }
        None
    }

    fn with(p: &Screenshot, used: &[bool], soft: bool) -> Option<Finder> {
        let (width, height) = p.size();
        // Half of the way to the most different neighbor
        let slack = |x: usize, y: usize| {
            if !soft {
                return CLOSE;
            }
            let near = |c: usize, size: usize| c.saturating_sub(1)..(c + 2).min(size);
            let most = near(y, height).flat_map(|y| near(x, width).map(move |x| (x, y))).map(|(nx, ny)| difference(p.rgb(nx, ny), p.rgb(x, y))).max();
            CLOSE + most.unwrap_or(0) / 2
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
            soft: false, misses: 0, middle: (0, 0), others: vec![], source: None, shrink: 1, last: Cell::new(0), turn: Cell::new(0),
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
            soft: false, misses: 0, middle: (0, 0), others: vec![], source: None, shrink: 1, last: Cell::new(0), turn: Cell::new(0),
        })
    }

    /// Where its top left corner is. Gives up when stop says so.
    pub fn find(&self, screen: &Screenshot, stop: impl Fn() -> bool + Sync) -> Option<(usize, usize)> {
        let (width, height) = screen.size();
        let (right, down) = (width.checked_sub(self.width)?, height.checked_sub(self.height)?);
        let groups = self.groups.each_ref().map(|dots| dots.iter().map(|&(x, y, c, slack)| (y * width + x, c, slack)).collect::<Vec<_>>());
        let around: Vec<_> = self.around.iter().map(|&(x, y, c, slack)| (y * width + x, c, slack)).collect();
        // Another text can hide behind a frame that is right, so with the larger differences allowed here each part must fit
        let parts: Vec<_> = if self.soft { self.groups[1].iter().map(|&(x, y, ..)| y / PART * self.width.div_ceil(PART) + x / PART).collect() } else { vec![] };
        let parts = &parts;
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
                .find(|&(x, y)| quick(y * width + x) && !stop() && groups.iter().all(|dots| fits(screen, y * width + x, dots, misses, true)) && fits(screen, y * width + x, around, misses, false) && sharp(screen, y * width + x, &groups[0]) && (parts.is_empty() || each_part(screen, y * width + x, &groups[1], parts)))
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
            // Clearly wrong, which nearly every place is after a few pixels. With room for chance, as the wrong ones may come first.
            let expected = i * allowed / 100;
            if misses > 4 + expected + expected.isqrt() {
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

/// True if no part of the drawing is mostly wrong
fn each_part(screen: &Screenshot, at: usize, drawing: &[(usize, [u8; 3], u8)], parts: &[usize]) -> bool {
    let (width, height) = screen.size();
    let mut counts = vec![(0, 0); parts.iter().max().map_or(0, |p| p + 1)];
    for (&(step, color, slack), &part) in drawing.iter().zip(parts) {
        counts[part].0 += 1;
        // Thin lines can be a pixel off at another size
        let (x, y) = ((at + step) % width, (at + step) / width);
        let near = |c: usize, size: usize| c.saturating_sub(1)..(c + 2).min(size);
        counts[part].1 += !near(y, height).any(|y| near(x, width).any(|x| difference(screen.rgb(x, y), color) <= slack)) as usize;
    }
    counts.iter().all(|&(all, wrong)| all < PART || wrong * 100 <= all * PART_MISSES)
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

    /// Every size had its turn after these
    const LOOKS: usize = 13;

    #[test]
    fn another_text_is_not_the_same_picture() {
        // Two texts as rows of blocks on the same large sign
        let point = |x: usize, y: usize, text: [u32; 5]| {
            let (column, row) = (x.wrapping_sub(150) / 18, y.wrapping_sub(255) / 18);
            if x < 4 || y < 4 || x > 595 || y > 595 { [15, 15, 25] }
            else if column < 16 && row < 5 && text[row] >> column & 1 == 1 { [250; 3] }
            else { [40, 90, 170] }
        };
        // Smooth edges: the average of 16 points
        let sign = |size: usize, text: [u32; 5]| image(size, size, |x, y| {
            let points = (0..16).map(|i| point((x * 8 + i % 4 * 2 + 1) * 75 / size, (y * 8 + i / 4 * 2 + 1) * 75 / size, text));
            points.fold([0u32; 3], |sum, c| [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]]).map(|c| (c / 16) as u8)
        });
        let (a, b) = ([0x76d5_3b9a, 0x1d4e_b26b, 0x5ac3_96d5, 0x3965_7ad2, 0x6b9c_d53a], [0x2d9a_e356, 0x6a5b_19cd, 0x35d6_ac71, 0x5c9b_63a5, 0x14e7_5b9c]);
        for (picture, size) in [(300, 270), (300, 300), (300, 330), (600, 540), (600, 600), (600, 660)] {
            let f = Finder::with_sizes(&sign(picture, a).into()).unwrap();
            let on = |text| { let s = sign(size, text); image(720, 700, move |x, y| if (30..30 + size).contains(&x) && (20..20 + size).contains(&y) { s.rgb(x - 30, y - 20) } else { [90; 3] }) };
            assert!((0..LOOKS).any(|_| f.spot(&on(a), || false).is_some()), "{picture} {size}");
            f.last.set(0);
            assert!((0..LOOKS).all(|_| f.spot(&on(b), || false).is_none()), "{picture} {size}");
        }
    }

    #[test]
    fn rough_sizes_come_first() {
        let near = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.001);
        let rough = [0.96, 1.04, 0.92, 1.08, 0.88, 1.12];
        assert!(near(&sizes(20, 10), &rough) );
        assert!(near(&sizes(120, 60)[..6], &rough) && sizes(120, 60).len() == 24);
    }

    #[test]
    #[ignore]
    fn measure_sizes() {
        let mut n = 77u32;
        let mut rnd = |m: u32| { n ^= n << 13; n ^= n >> 17; n ^= n << 5; n % m };
        for size in [48usize, 64, 100, 128, 180, 256, 400, 520, 800, 1000] {
            let (mut found, mut all, mut wrong, mut off, mut looks, mut slow) = (0, 0, 0, 0, 0, std::time::Duration::ZERO);
            let mut prepare = std::time::Duration::ZERO;
            for _ in 0..6 {
                let mut color = || [rnd(256) as u8, rnd(256) as u8, rnd(256) as u8];
                let (ground, edge) = (color(), color());
                let colors: Vec<_> = (0..6).map(|_| color()).collect();
                let shapes: Vec<_> = colors.iter().map(|&c| (0.15 + rnd(70) as f32 / 100.0, 0.15 + rnd(70) as f32 / 100.0, 0.05 + rnd(15) as f32 / 100.0, c)).collect();
                let point = |x: f32, y: f32| {
                    let mut c = if (0.07..0.93).contains(&x) && (0.07..0.93).contains(&y) { ground } else { edge };
                    shapes.iter().for_each(|&(a, b, r, s)| if (x - a).hypot(y - b) < r { c = s });
                    c
                };
                let draw = |size: usize| image(size, size, |x, y| {
                    let points = (0..16).map(|i| point((x as f32 + (i % 4) as f32 / 4.0 + 0.125) / size as f32, (y as f32 + (i / 4) as f32 / 4.0 + 0.125) / size as f32));
                    points.fold([0u32; 3], |sum, c| [sum[0] + c[0] as u32, sum[1] + c[1] as u32, sum[2] + c[2] as u32]).map(|c| (c / 16) as u8)
                });
                let t = std::time::Instant::now();
                let Some(f) = Finder::with_sizes(&draw(size).into()) else { continue };
                prepare = prepare.max(t.elapsed());
                for percent in [88, 90, 93, 97, 100, 103, 106, 110, 112] {
                    let shown = draw((size * percent + 50) / 100);
                    let side = shown.size().0;
                    let (left, top) = (rnd(97) as usize, rnd(97) as usize);
                    let screen = image(side + 200, side + 100, |x, y| if (left..left + side).contains(&x) && (top..top + side).contains(&y) { shown.rgb(x - left, y - top) } else { [(90 + x / 40) as u8, 90, (70 + y / 30) as u8] });
                    all += 1;
                    for look in 1..=LOOKS {
                        let t = std::time::Instant::now();
                        let at = f.spot(&screen, || false);
                        slow = slow.max(t.elapsed());
                        if let Some((x, y)) = at {
                            looks = looks.max(look);
                            let middle = |v: usize, start: usize| v.abs_diff(start + side / 2);
                            off = off.max(middle(x, left).max(middle(y, top)));
                            if (left..left + side).contains(&x) && (top..top + side).contains(&y) { found += 1 } else { wrong += 1 }
                            break;
                        }
                    }
                }
                let empty = image(700, 500, |x, y| [(90 + x / 40) as u8, 90, (70 + y / 30) as u8]);
                wrong += (0..LOOKS).any(|_| f.spot(&empty, || false).is_some()) as usize;
            }
            println!("SIZES {size}: found {found} of {all}, wrong {wrong}, at most {off} from the middle, {looks} looks, slowest look {slow:?}, prepared in {prepare:?}");
        }
    }

    #[test]
    fn large_pictures_in_other_sizes() {
        // A framed button with a disc and a bar, drawn at any size
        let draw = |size: usize| {
            let point = |x: f32, y: f32| {
                if !(0.07..0.93).contains(&x) || !(0.07..0.93).contains(&y) { [20, 20, 30] }
                else if (x - 0.35).hypot(y - 0.4) < 0.18 { [240, 200, 40] }
                else if (0.3..0.8).contains(&x) && (0.68..0.78).contains(&y) { [250, 250, 250] }
                else { [40, 120, 200] }
            };
            // Smooth edges, as games draw them: the average of 16 points
            image(size, size, |x, y| {
                let points = (0..16).map(|i| point((x as f32 + (i % 4) as f32 / 4.0 + 0.125) / size as f32, (y as f32 + (i / 4) as f32 / 4.0 + 0.125) / size as f32));
                points.fold([0u32; 3], |sum, c| [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]]).map(|c| (c / 16) as u8)
            })
        };
        for size in [64, 100, 128, 300, 600] {
            let f = Finder::with_sizes(&draw(size).into()).unwrap();
            for percent in [90, 93, 100, 105, 110] {
                let shown = draw(size * percent / 100);
                let side = shown.size().0;
                let screen = image(760, 700, |x, y| if (50..50 + side).contains(&x) && (20..20 + side).contains(&y) { shown.rgb(x - 50, y - 20) } else { [90, 90, 90] });
                assert!((0..LOOKS).any(|_| f.spot(&screen, || false).is_some()), "{size} pixels at {percent}%");
            }
        }
    }

    #[test]
    fn as_many_wrong_pixels_as_allowed_are_no_problem() {
        let rgb = |i: usize| if (i % 60 / 6 + i / 60 / 5) % 2 == 0 { [230, 220, 90] } else { [30, 30, 50] };
        let finder = Finder::new(&Screenshot::new(60, 40, (0..2400).flat_map(rgb).collect()).into()).unwrap();
        let (mut n, mut lost) = (1u32, 0);
        for _ in 0..200 {
            // 10% wrong, 15% are allowed
            let mut bad = vec![false; 2400];
            while bad.iter().filter(|b| **b).count() < 240 {
                n ^= n << 13;
                n ^= n >> 17;
                n ^= n << 5;
                bad[n as usize % 2400] = true;
            }
            let screen = Screenshot::new(60, 40, (0..2400).flat_map(|i| if bad[i] { [130, 0, 255] } else { rgb(i) }).collect());
            lost += finder.find(&screen, || false).is_none() as usize;
        }
        // About 1 in 300 is given up too early, which keeps the search fast. Without the room for chance it is 1 in 16.
        assert!(lost <= 2, "{lost}");
    }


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
        assert!((0..LOOKS).all(|_| sizes.spot(&image(400, 300, |_, _| [40, 40, 60]), || false).is_none()));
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
            (0..LOOKS).find_map(|_| f.spot(on, || false))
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
            assert!((0..LOOKS).all(|_| f.spot(&image(200, 120, |_, _| ground), || false).is_none()));
        }
        // Plain light ground, and a light box of the same size
        assert!((0..LOOKS).all(|_| f.spot(&image(200, 120, |_, _| [235, 230, 215]), || false).is_none()));
        let square = image(200, 120, |x, y| if (70..120).contains(&x) && (30..80).contains(&y) { [235, 230, 215] } else { [40; 3] });
        assert!((0..LOOKS).all(|_| f.spot(&square, || false).is_none()));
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
