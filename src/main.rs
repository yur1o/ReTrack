#![windows_subsystem = "windows"]
//! ReTrack: records what you do with the mouse and keyboard, and plays it back.
mod app;
mod steps;
mod text;
mod win;

use app::with;
use slint::{ComponentHandle, PhysicalPosition, Timer};
use std::path::PathBuf;
use std::time::Duration;
use ui::{Api, App};

/// Macros and settings live next to the program. "--data folder" uses another folder.
fn data_folder() -> PathBuf {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--data" {
            if let Some(folder) = args.next() {
                return folder.into();
            }
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent().map(PathBuf::from).unwrap_or_default()
}

fn main() {
    if let Err(e) = run() {
        let mut text = format!("ReTrack could not start: {e}");
        if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
            text += "\n\nIt keeps macros and settings next to itself, so it must be in a folder you can write to, such as Documents.";
        }
        win::error(&text, false);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let folder = data_folder();
    std::fs::create_dir_all(&folder)?;
    let folder = std::path::absolute(folder)?;
    if !win::only_one(&folder.to_string_lossy()) {
        return Ok(());
    }

    let app = App::new()?;
    wire(&app);
    app::start(app.clone_strong(), &folder)?;
    app.show()?;
    // The window only has a place once it is on screen
    let window = app.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        win::no_raw_input();
        with(move |s| {
            if let (Some((x, y)), Some(w)) = (s.window_at(), window.upgrade()) {
                w.window().set_position(PhysicalPosition::new(x, y));
            }
            s.measure_screen();
        })
    });
    let around = Timer::default();
    around.start(slint::TimerMode::Repeated, Duration::from_millis(500), || with(|s| s.look_around()));
    slint::run_event_loop()?;
    app::finish();
    Ok(())
}

fn wire(app: &App) {
    let api = app.global::<Api>();
    api.on_dismiss_notice(|| with(|s| s.dismiss()));
    api.on_record(|| with(|s| s.record()));
    api.on_play(|| with(|s| s.play()));
    api.on_pause(|| with(|s| s.pause()));
    api.on_toggle_clicker(|| with(|s| s.toggle_clicker()));
    api.on_options_changed(|| with(|s| s.read_settings()));
    api.on_settings_changed(|| with(|s| s.read_settings()));

    api.on_select(|i| with(move |s| s.select(i as usize)));
    api.on_rename(|i, name| with(move |s| s.rename(i as usize, &name)));
    api.on_delete(|i| with(move |s| s.delete(i as usize)));
    api.on_import(|| with(|s| s.import()));
    api.on_open_folder(|| with(|s| s.open_folder()));

    api.on_row_clicked(|i, shift, ctrl| with(move |s| s.row_clicked(i as usize, shift, ctrl)));
    api.on_select_all(|| with(|s| s.select_all()));
    api.on_delete_rows(|| with(|s| s.delete_rows()));
    api.on_set_wait(|ms| with(move |s| s.set_wait(ms)));
    api.on_add_click(|| with(|s| s.add_click()));
    api.on_add_key(|| with(|s| s.add_key()));
    api.on_add_watch(|picture| with(move |s| s.add_watch(picture)));
    api.on_set_give_up(|seconds| with(move |s| s.set_give_up(seconds)));
    api.on_set_go_on(|on| with(move |s| s.set_go_on(on)));
    api.on_edit_picture(|| with(|s| s.edit_picture()));
    api.on_cut_press(|x, y, radius, keep| {
        with(move |s| {
            let reach = s.cut_reach();
            s.cut(|c| c.press((x, y), radius, keep, reach))
        })
    });
    api.on_cut_drag(|x, y| with(move |s| s.cut(|c| c.drag((x, y)))));
    api.on_cut_release(|| with(|s| s.cut(|c| c.release())));
    api.on_cut_background(|| {
        with(|s| {
            let reach = s.cut_reach();
            s.cut(|c| c.remove_background(reach))
        })
    });
    api.on_cut_reset(|| with(|s| s.cut(|c| c.reset())));
    api.on_cut_undo(|| with(|s| s.cut(|c| c.undo())));
    api.on_cut_done(|| with(|s| s.close_cut(true)));
    api.on_cut_cancel(|| with(|s| s.close_cut(false)));
    api.on_undo(|| with(|s| s.step_back(false)));
    api.on_redo(|| with(|s| s.step_back(true)));

    api.on_pick_spot(|| with(|s| s.pick_spot()));
    api.on_change_hotkey(|i| with(move |s| s.change_hotkey(i as usize)));
    api.on_reset_hotkeys(|| with(|s| s.reset_hotkeys()));
    api.on_test_webhook(|| with(|s| s.test_webhook()));

    // Windows gets the new size a moment later
    api.on_resized(|| {
        Timer::single_shot(Duration::from_millis(50), || {
            with(|s| s.measure_screen());
            win::keep_on_screen();
        })
    });
    api.on_view_changed(|| with(|s| s.view_changed()));
    api.on_drag(win::drag);
    let window = app.as_weak();
    api.on_minimize(move || {
        with(|s| s.view_changed());
        if let Some(w) = window.upgrade() {
            w.window().set_minimized(true);
        }
    });
    api.on_close(|| {
        let _ = slint::quit_event_loop();
    });
}
