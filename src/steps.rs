//! The list in the editor. Builds a line only when it is on screen.
use crate::text;
use engine::edit::{self, Kind, Row};
use engine::model::{Action, Button, Look, Macro, Watch};
use engine::look::Picture;
use engine::target::key_name;
use slint::{Color, Image, Model, ModelNotify, ModelTracker, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::BTreeSet;
use ui::{StepKind, StepRow};

#[derive(Default)]
pub struct Steps {
    data: RefCell<Data>,
    notify: ModelNotify,
}

#[derive(Default)]
struct Data {
    rows: Vec<Row>,
    /// Where the mouse is at each line
    at: Vec<Option<(i32, i32)>>,
    /// What the steps wait for
    pictures: Vec<(Image, bool)>,
    selected: BTreeSet<usize>,
    /// Where a Shift click starts from
    anchor: usize,
}

impl Steps {
    pub fn show(&self, m: &Macro) {
        let rows = edit::rows(m);
        let (mut at, mut pos, mut step) = (Vec::with_capacity(rows.len()), None, 0);
        for r in &rows {
            // The place where the line starts, not where a click drifted to
            for s in &m.steps[step..(r.steps.start + 1).min(m.steps.len())] {
                if let Action::Move { x, y } = s.action {
                    pos = Some((x, y));
                }
            }
            step = r.steps.start + 1;
            at.push(pos);
        }
        *self.data.borrow_mut() = Data { rows, at, pictures: m.pictures.iter().map(|p| (image(p), p.click)).collect(), ..Default::default() };
        self.notify.reset();
    }

    pub fn click(&self, row: usize, shift: bool, ctrl: bool) {
        let mut d = self.data.borrow_mut();
        if row >= d.rows.len() {
            return;
        }
        if !ctrl {
            d.selected.clear();
        }
        if shift {
            let (a, b) = (d.anchor.min(row), d.anchor.max(row));
            d.selected.extend(a..=b);
        } else {
            if !d.selected.remove(&row) {
                d.selected.insert(row);
            }
            d.anchor = row;
        }
        drop(d);
        self.repaint();
    }

    pub fn select_all(&self) {
        let mut d = self.data.borrow_mut();
        d.selected = (0..d.rows.len()).collect();
        drop(d);
        self.repaint();
    }

    pub fn selected(&self) -> Vec<Row> {
        let d = self.data.borrow();
        d.selected.iter().map(|&i| d.rows[i].clone()).collect()
    }

    /// Numbers of the selected lines, to select them again after a change
    pub fn selection(&self) -> BTreeSet<usize> {
        self.data.borrow().selected.clone()
    }

    pub fn select(&self, lines: BTreeSet<usize>) {
        let mut d = self.data.borrow_mut();
        d.anchor = lines.first().copied().unwrap_or(0);
        d.selected = lines;
        drop(d);
        self.repaint();
    }

    /// The first selected step that waits for the screen
    pub fn watch(&self) -> Option<Watch> {
        let d = self.data.borrow();
        d.selected.iter().find_map(|&i| if let Kind::Watch(w) = d.rows[i].kind { Some(w) } else { None })
    }

    /// Selects the line that holds this step
    pub fn select_step(&self, step: usize) {
        let row = self.data.borrow().rows.iter().position(|r| r.steps.contains(&step));
        if let Some(row) = row {
            self.click(row, false, false);
        }
    }

    // Keeps the scroll position, unlike a reset
    fn repaint(&self) {
        for i in 0..self.row_count() {
            self.notify.row_changed(i);
        }
    }
}

/// Removed parts are see-through
fn image(p: &Picture) -> Image {
    let (width, height) = p.shot.size();
    Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&p.rgba(), width as u32, height as u32))
}

fn button(b: Button) -> &'static str {
    match b {
        Button::Left => "left",
        Button::Right => "right",
        Button::Middle => "middle",
        Button::X1 => "back",
        Button::X2 => "forward",
    }
}

impl Model for Steps {
    type Data = StepRow;

    fn row_count(&self) -> usize {
        self.data.borrow().rows.len()
    }

    fn row_data(&self, i: usize) -> Option<StepRow> {
        let d = self.data.borrow();
        let r = d.rows.get(i)?;
        let place = d.at[i].map(|(x, y)| format!("at {x}, {y}")).unwrap_or_default();
        let (mut color, mut picture) = (Color::default(), Image::default());
        let (kind, title, detail) = match r.kind {
            Kind::Move { x, y } => (StepKind::Move, "Move mouse".into(), format!("to {x}, {y}")),
            // Keeps the wait at the end of a recording
            Kind::Camera { dx: 0, dy: 0 } if r.length == 0 => (StepKind::Wait, "Wait".into(), String::new()),
            Kind::Camera { dx, dy } => (StepKind::Camera, "Turn camera".into(), format!("by {dx}, {dy}")),
            Kind::Click(b) => (StepKind::Click, format!("Click {}", button(b)), place),
            Kind::Press(b) => (StepKind::Click, format!("Hold {}", button(b)), place),
            Kind::Release(b) => (StepKind::Click, format!("Release {}", button(b)), place),
            Kind::Tap(k) => (StepKind::Key, format!("Press {}", key_name(k)), String::new()),
            Kind::KeyDown(k) => (StepKind::Key, format!("Hold {}", key_name(k)), String::new()),
            Kind::KeyUp(k) => (StepKind::Key, format!("Release {}", key_name(k)), String::new()),
            Kind::Watch(Watch { look: Look::Color { x, y, rgb: [r, g, b] }, .. }) => {
                color = Color::from_rgb_u8(r, g, b);
                (StepKind::Color, "Wait for color".into(), format!("#{r:02X}{g:02X}{b:02X} at {x}, {y}"))
            }
            Kind::Watch(Watch { look: Look::Picture(i), .. }) => {
                let click;
                (picture, click) = d.pictures.get(i).cloned().unwrap_or_default();
                (StepKind::Picture, if click { "Click picture" } else { "Wait for picture" }.into(), format!("{} x {}", picture.size().width, picture.size().height))
            }
            Kind::Scroll { delta, sideways } => {
                let way = match (sideways, delta > 0) {
                    (false, true) => "up",
                    (false, false) => "down",
                    (true, true) => "right",
                    (true, false) => "left",
                };
                let notches = (delta.unsigned_abs() as u64).div_ceil(120);
                (StepKind::Scroll, format!("Scroll {way}"), text::count(notches, "notch").replace("notchs", "notches"))
            }
        };
        Some(StepRow {
            kind,
            title: title.into(),
            detail: detail.into(),
            wait: text::wait(r.wait).into(),
            selected: d.selected.contains(&i),
            color,
            picture,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}
