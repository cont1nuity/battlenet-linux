mod avatars;
mod chat;
mod controller;
mod desktop;
mod embed;
mod gifts;
mod help;
mod icons;
mod news;
mod tray;
mod ui;
mod web;

slint::include_modules!();

/// Builds the window, connects it to the app state and runs until it closes.
/// The window is an X11 window (Xwayland on a Wayland desktop), so the page window can be moved into it.
static X11_EMBED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn x11_embed() -> bool {
    X11_EMBED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Makes the toolkit open an X11 window even on a Wayland desktop; returns what to put back once it has.
fn prefer_x11() -> Option<Option<std::ffi::OsString>> {
    if std::env::var_os("DISPLAY").is_none() || std::env::var_os("BNR_WAYLAND").is_some() {
        return None;
    }
    let saved = std::env::var_os("WAYLAND_DISPLAY");
    // SAFETY: called first thing in `run`, before any other thread exists.
    unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
    Some(saved)
}

/// Opaque windows drawn by the software renderer. The GL renderer opens windows with an alpha channel on X11, and
/// a window that is being resized then shows the desktop through the strip it has not drawn into yet; a plain
/// 24-bit window shows its own background colour there instead (see `embed::set_background`).
/// `SLINT_BACKEND` still wins, for anyone who wants another renderer.
fn opaque_windows() -> Result<(), slint::PlatformError> {
    let mut selector = slint::BackendSelector::new().with_winit_window_attributes_hook(|attrs| attrs.with_transparent(false));
    if std::env::var_os("SLINT_BACKEND").is_none() {
        selector = selector.backend_name("winit".into()).renderer_name("software".into());
    }
    selector.select()
}

pub fn run() -> Result<(), slint::PlatformError> {
    log_panics();
    let _ = slint::set_xdg_app_id("bnr");
    let wayland = prefer_x11();
    opaque_windows()?;
    let win = MainWindow::new()?;
    let app = std::rc::Rc::new(std::cell::RefCell::new(controller::App::new(win.as_weak(), true)));
    app.borrow_mut().start_social();
    let _timer = ui::wire(&win, &app);
    win.global::<Social>().set_open(true);
    win.show()?;
    // Games and helpers started from here still get the desktop they expect.
    if let Some(saved) = wayland {
        if let Some(w) = saved {
            // SAFETY: the loop has not started and nothing else is running yet.
            unsafe { std::env::set_var("WAYLAND_DISPLAY", w) };
        }
        X11_EMBED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // Closing the window may only hide it (tray); the app ends when something asks the loop to quit.
    slint::run_event_loop_until_quit()?;
    win.hide()
}

/// Opens the window with chat events already applied and no network, for previews and screenshots.
pub fn run_preview(events: Vec<bnr_core::social::Event>) -> Result<(), slint::PlatformError> {
    opaque_windows()?;
    let win = MainWindow::new()?;
    let app = std::rc::Rc::new(std::cell::RefCell::new(controller::App::new(win.as_weak(), false)));
    {
        let mut a = app.borrow_mut();
        for e in events {
            a.chat.apply(e);
        }
    }
    let _timer = ui::wire(&win, &app);
    win.global::<Social>().set_open(true);
    win.run()
}

/// Keeps a record of any crash next to the other state files, so it can be reported.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let dir = controller::state_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let _ = writeln!(f, "{info}\n{}\n", std::backtrace::Backtrace::force_capture());
        }
        default(info);
    }));
}
