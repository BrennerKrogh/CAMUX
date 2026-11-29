mod app;
mod code_map;
mod diagnostics;
mod editor;
mod fonts;
mod format;
mod github;
mod inkling;
mod slack;
mod terminal;
mod theme;
mod tracker;
mod workspace;

use eframe::egui;

/// Whether another copy of camux is running. Two copies would both restore
/// the saved workspace, resuming every conversation twice, and then overwrite
/// each other's saved state.
///
/// Also returns the lock this copy now holds, which must be kept until the
/// process exits. If the lock file cannot be used at all, camux runs anyway.
fn another_copy_is_running() -> (bool, Option<std::fs::File>) {
    use std::os::fd::AsRawFd as _;

    let Some(directory) = std::env::home_dir().map(|home| home.join(".camux")) else {
        return (false, None);
    };
    let _ = std::fs::create_dir_all(&directory);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("camux.lock"))
    else {
        return (false, None);
    };
    // SAFETY: the descriptor is open; the lock is released when it closes.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    (!locked, Some(file))
}

fn main() -> eframe::Result {
    let (taken, _lock) = another_copy_is_running();
    if taken {
        eprintln!("camux is already running");
        return Ok(());
    }

    // `--diagnostics` starts with the diagnostics menu open.
    let open_menu = std::env::args()
        .skip(1)
        .any(|arg| arg == "--diagnostics")
        .then_some(app::Menu::Diagnostics);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("camux")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([720.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "camux",
        options,
        Box::new(move |cc| {
            let options = app::Options {
                open_menu,
                launch: Some(terminal::Launch::login_shell()),
                // With no home directory there is nowhere to keep state.
                state_file: std::env::home_dir().map(|home| home.join(".camux/state.json")),
                inkling: true,
                tracker: true,
            };
            Ok(Box::new(app::CamuxApp::new(cc, options)))
        }),
    )
}
