//! The types every other part shares.
use crate::look::Picture;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button { Left, Right, Middle, X1, X2 }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Key {
    /// Hardware scan code, which is what games read
    pub scan: u16,
    pub extended: bool,
    /// Windows virtual key, used for names and hotkeys
    pub vk: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Cursor position in pixels. From the target window's inside corner if the macro has a target, else from the screen.
    Move { x: i32, y: i32 },
    /// Raw mouse movement, for turning a game camera
    MoveBy { dx: i32, dy: i32 },
    Button { button: Button, down: bool },
    /// 120 is one notch. Positive is up, or right when sideways.
    Wheel { delta: i32, sideways: bool },
    Key { key: Key, down: bool },
    /// Stands still until something is on the screen
    Watch(Watch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    pub look: Look,
    /// Seconds before it gives up
    pub limit: u32,
    /// After giving up: true plays on, false stops the macro
    pub go_on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// This red, green and blue at this place, measured like Move
    Color { x: i32, y: i32, rgb: [u8; 3] },
    /// Place in the macro's list of pictures. It may be anywhere in the window.
    Picture(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// Microseconds to wait before this action
    pub wait: u64,
    pub action: Action,
}

/// The window a macro belongs to
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// Program file name, for example RobloxPlayerBeta.exe
    pub exe: String,
    pub title: String,
    /// Inside size when it was recorded
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Macro {
    pub steps: Vec<Step>,
    pub target: Option<Target>,
    /// What the steps wait for
    pub pictures: Vec<Arc<Picture>>,
}

impl Macro {
    /// Length in microseconds, without the time it waits for the screen
    pub fn duration(&self) -> u64 {
        self.steps.iter().map(|s| s.wait).sum()
    }
    /// True if it waits for something on the screen
    pub fn watches(&self) -> bool {
        self.steps.iter().any(|s| matches!(s.action, Action::Watch(_)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hotkey {
    pub vk: u16,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Put on every input we send, so our own hooks can tell it apart
pub const OUR_INPUT: usize = 0x5254_5243;
