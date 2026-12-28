use crate::model::{Action, Button, Key, Macro, Step};
use std::{
    fmt::Write as _,
    fs, io,
    io::Write as _,
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

/// Longest macro, a year in microseconds
pub(crate) const MAX_TIME: u64 = 366 * 24 * 3600 * 1_000_000;
/// Room for hours of nonstop mouse movement
const MAX_BYTES: u64 = 512 << 20;

/// Readable text file, ending in .retrack. Never leaves a half written file behind.
pub fn save(path: &Path, m: &Macro) -> io::Result<()> {
    let text = to_text(m)?;
    // Reading it back proves the file will open again
    if parse(&text)? != *m {
        return Err(error("This macro cannot be saved without losing something."));
    }
    write_safely(path, text.as_bytes())
}

pub fn load(path: &Path) -> io::Result<Macro> {
    parse(&read_text(path)?)
}

fn to_text(m: &Macro) -> io::Result<String> {
    let mut s = String::with_capacity(m.steps.len() * 16 + 256);
    s.push_str("retrack 1\n# Microseconds to wait, then what to do. m is a mouse move, turn is a camera move.\n");
    if let Some(t) = &m.target {
        let _ = writeln!(s, "window {}", serde_json::to_string(t)?);
    }
    for step in &m.steps {
        let _ = write!(s, "{} ", step.wait);
        let _ = match step.action {
            Action::Move { x, y } => writeln!(s, "m {x} {y}"),
            Action::MoveBy { dx, dy } => writeln!(s, "turn {dx} {dy}"),
            Action::Button { button, down } => {
                writeln!(s, "{} {}", if down { "down" } else { "up" }, button_name(button))
            }
            Action::Wheel { delta, sideways } => {
                writeln!(s, "{} {delta}", if sideways { "tilt" } else { "wheel" })
            }
            Action::Key { key, down } => writeln!(
                s,
                "{} {} {}{}",
                if down { "keydown" } else { "keyup" },
                key.scan,
                key.vk,
                if key.extended { " ext" } else { "" }
            ),
        };
    }
    s.push_str("end\n");
    Ok(s)
}

fn parse(text: &str) -> io::Result<Macro> {
    let mut lines = text.lines().enumerate();
    let version = lines.next().and_then(|(_, l)| l.trim_end().strip_prefix("retrack "));
    match version {
        Some("1") => {}
        Some(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => {
            return Err(error("This macro was made by a newer version of ReTrack. Update ReTrack to open it."));
        }
        _ => return Err(damaged(1, "this is not a ReTrack macro")),
    }

    let mut m = Macro::default();
    let mut total = 0u64;
    let mut ended = false;
    for (i, line) in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if ended {
            return Err(damaged(i + 1, "there is something after the end"));
        }
        if line == "end" {
            ended = true;
        } else if let Some(json) = line.strip_prefix("window ") {
            if m.target.is_some() {
                return Err(damaged(i + 1, "a second window"));
            }
            m.target = Some(serde_json::from_str(json).map_err(|_| damaged(i + 1, "the window is not readable"))?);
        } else {
            let step = parse_step(line).ok_or_else(|| damaged(i + 1, "this step is not readable"))?;
            total = add_time(total, step.wait).ok_or_else(|| damaged(i + 1, "the wait is too long"))?;
            m.steps.push(step);
        }
    }
    if !ended {
        return Err(damaged(text.lines().count(), "the file is cut off here"));
    }
    Ok(m)
}

fn parse_step(line: &str) -> Option<Step> {
    let mut words = line.split_ascii_whitespace();
    let wait = words.next()?.parse().ok()?;
    let word = words.next()?;
    let action = match word {
        "m" => Action::Move { x: number(words.next()?)?, y: number(words.next()?)? },
        "turn" => Action::MoveBy { dx: number(words.next()?)?, dy: number(words.next()?)? },
        "down" | "up" => {
            let name = words.next()?;
            let button = [Button::Left, Button::Right, Button::Middle, Button::X1, Button::X2]
                .into_iter()
                .find(|b| button_name(*b) == name)?;
            Action::Button { button, down: word == "down" }
        }
        "wheel" | "tilt" => Action::Wheel { delta: number(words.next()?)?, sideways: word == "tilt" },
        "keydown" | "keyup" => {
            let (scan, vk) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
            let extended = match words.next() {
                None => false,
                Some("ext") => true,
                Some(_) => return None,
            };
            Action::Key { key: Key { scan, extended, vk }, down: word == "keydown" }
        }
        _ => return None,
    };
    words.next().is_none().then_some(Step { wait, action })
}

fn button_name(b: Button) -> &'static str {
    match b {
        Button::Left => "left",
        Button::Right => "right",
        Button::Middle => "middle",
        Button::X1 => "x1",
        Button::X2 => "x2",
    }
}

/// A position or distance no real screen goes past
pub(crate) fn number(s: &str) -> Option<i32> {
    s.parse().ok().filter(|n| (-1_000_000..=1_000_000).contains(n))
}

pub(crate) fn add_time(total: u64, wait: u64) -> Option<u64> {
    total.checked_add(wait).filter(|t| *t <= MAX_TIME)
}

pub(crate) fn error(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

pub(crate) fn damaged(line: usize, why: &str) -> io::Error {
    // It can quote the file, and a file can hold anything
    let why: String = why.chars().take(80).collect();
    error(format!("Line {line}: {why}."))
}

/// Reads a UTF-8 file, with or without the mark Notepad puts in front
pub(crate) fn read_text(path: &Path) -> io::Result<String> {
    if fs::metadata(path)?.len() > MAX_BYTES {
        return Err(error("This file is too big to be a macro."));
    }
    let mut text = String::from_utf8(fs::read(path)?).map_err(|e| {
        let good = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        damaged(good.iter().filter(|b| **b == b'\n').count() + 1, "this is not text")
    })?;
    if text.starts_with('\u{feff}') {
        text.drain(..3);
    }
    Ok(text)
}

/// Writes a temporary file next to it first, so the old file stays whole if something goes wrong
pub(crate) fn write_safely(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!("retrack-{}-{n}.tmp", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::Target;
    use std::path::PathBuf;

    /// An empty temporary folder
    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("retrack-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One of every kind of step
    pub(crate) fn sample() -> Macro {
        let key = Key { scan: 0x1d, extended: true, vk: 0xa3 };
        let mut actions = vec![
            Action::Move { x: -1920, y: 1_000_000 },
            Action::MoveBy { dx: -3, dy: 7 },
            Action::Wheel { delta: -120, sideways: false },
            Action::Wheel { delta: 40, sideways: true },
            Action::Key { key, down: true },
            Action::Key { key, down: false },
            Action::Key { key: Key { scan: 65535, extended: false, vk: 65535 }, down: true },
        ];
        for button in [Button::Left, Button::Right, Button::Middle, Button::X1, Button::X2] {
            actions.push(Action::Button { button, down: true });
            actions.push(Action::Button { button, down: false });
        }
        Macro {
            steps: actions.into_iter().enumerate().map(|(i, action)| Step { wait: i as u64 * 1001, action }).collect(),
            target: Some(Target {
                exe: "a \"b\" \\ c.exe".into(),
                title: " end\r\nwindow {}\n# \u{2028}\u{0} \u{1F600} | \t ".into(),
                width: 800,
                height: 599,
            }),
        }
    }

    #[test]
    fn round_trip_and_replace() {
        let dir = temp("format");
        let path = dir.join("a.retrack");
        for m in [Macro::default(), sample()] {
            save(&path, &m).unwrap();
            assert_eq!(load(&path).unwrap(), m);
        }
        // Edited in Notepad
        let text = format!("\u{feff}{}", fs::read_to_string(&path).unwrap().replace('\n', "\r\n"));
        fs::write(&path, text).unwrap();
        assert_eq!(load(&path).unwrap(), sample());

        // A macro that would not load again is refused and the old file stays
        let mut bad = sample();
        bad.steps[0].wait = u64::MAX;
        assert!(save(&path, &bad).is_err());
        assert_eq!(load(&path).unwrap(), sample());
        assert!(save(&dir, &sample()).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::write(&path, b"retrack 1\n5 m 1 1\n\xff\xfe").unwrap();
        assert!(load(&path).unwrap_err().to_string().starts_with("Line 3:"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_errors() {
        let fails = |text: &str, want: &str| {
            let e = parse(text).unwrap_err().to_string();
            assert!(e.contains(want), "{text:?} gave {e:?}");
        };
        fails("", "Line 1");
        fails("hello", "Line 1");
        fails("retrack 2\nanything", "newer version");
        fails("retrack 99999999999999999999", "newer version");
        fails("retrack 1\n5 m 1 2\n5 m 1", "Line 3");
        fails("retrack 1\n5 m 1 2\n", "Line 2: the file is cut off");
        fails("retrack 1\n5 m 1 2\nend\n5 m 1 2", "Line 4");
        fails("retrack 1\nwindow {\nend", "Line 2: the window");
        for step in ["-1 m 1 1", "5 m 1 1 1", "5 m 1 9999999", "5 down side", "5 keydown 1 1 no", "5 keydown 70000 1", "5 jump", "99999999999999 m 1 1"] {
            fails(&format!("retrack 1\n\n{step}\nend"), "Line 3");
        }
    }

    #[test]
    fn never_panics() {
        let good = to_text(&sample()).unwrap().into_bytes();
        let mut seed = 1u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize
        };
        for _ in 0..50_000 {
            let mut bytes = good.clone();
            for _ in 0..next() % 4 + 1 {
                let at = next() % bytes.len();
                match next() % 3 {
                    0 => bytes[at] = next() as u8,
                    1 => drop(bytes.remove(at)),
                    _ => bytes.insert(at, b"0123456789-\n {}"[next() % 15]),
                }
            }
            if let Ok(m) = parse(&String::from_utf8_lossy(&bytes)) {
                m.duration();
            }
        }
        for cut in 0..good.len() - 1 {
            assert!(parse(&String::from_utf8_lossy(&good[..cut])).is_err());
        }
    }

    /// Run with: test --release -p engine speed -- --nocapture
    #[test]
    fn speed() {
        let dir = temp("format-speed");
        let path = dir.join("a.retrack");
        let steps = (0..100_000).map(|i| Step { wait: 1000 + i as u64 % 977, action: Action::Move { x: i % 1920, y: i % 1080 } });
        let m = Macro { steps: steps.collect(), target: None };
        let t = std::time::Instant::now();
        save(&path, &m).unwrap();
        println!("save 100,000 steps: {:?}, {} bytes", t.elapsed(), fs::metadata(&path).unwrap().len());
        let t = std::time::Instant::now();
        assert_eq!(load(&path).unwrap(), m);
        println!("load 100,000 steps: {:?}", t.elapsed());
        fs::remove_dir_all(dir).unwrap();
    }
}
