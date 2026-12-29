//! Records, plays, stores and edits macros. Knows nothing about the window.
pub mod model;

// Input: talks to Windows
pub mod capture;
pub mod clicker;
pub mod hotkeys;
pub mod look;
pub mod pick;
pub mod play;
pub mod record;
pub mod target;

// Data: files and editing
pub mod cutout;
pub mod edit;
pub mod format;
pub mod library;
pub mod screenshot;
pub mod settings;
pub mod webhook;
