mod avatars;
mod changelog;
mod chat;
mod controller;
mod desktop;
mod downloads;
mod folder;
mod gifts;
mod help;
mod icons;
mod instance;
mod news;
mod official;
mod pixweb;
mod problem;
mod selfupdate;
mod tray;
mod ui;
mod web;
mod wlweb;

slint::include_modules!();

/// Names the window "bnet-client", the `StartupWMClass` of the desktop entries: that is how a desktop ties a window to
/// its entry and so to its icon. Without it the window is named after the program (`bnet-client-gui`), matches no
/// entry, and the desktop may pick another one that is called Battle.net.
fn select_backend() -> Result<(), slint::PlatformError> {
    // Wayland when the session is one, else X11 (the window system picks by what is set: WAYLAND_DISPLAY, then DISPLAY).
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        return Err(slint::PlatformError::Other("no display to open a window on (neither WAYLAND_DISPLAY nor DISPLAY is set)".into()));
    }
    slint::BackendSelector::new().select()?;
    slint::set_xdg_app_id("bnet-client")
}

pub fn run() -> Result<(), slint::PlatformError> {
    let minimized = std::env::args().any(|a| a == "--minimized");
    let listener = match instance::claim(!minimized) {
        instance::Claim::Running => return Ok(()),
        instance::Claim::Mine(l) => l,
    };
    bnet_core::config::migrate_legacy_dirs();
    bnet_core::login::migrate_logs();
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".into());
    bnet_core::login::note_launcher(&format!(
        "start {}, session {}, wayland {}, display {}, appimage {}, args {}",
        selfupdate::VERSION,
        var("XDG_SESSION_TYPE"),
        var("WAYLAND_DISPLAY"),
        var("DISPLAY"),
        std::env::var_os("APPIMAGE").is_some(),
        std::env::args().skip(1).collect::<Vec<_>>().join(" "),
    ));
    desktop::refresh_autostart();
    log_panics();
    select_backend()?;
    let win = MainWindow::new()?;
    let app = std::rc::Rc::new(std::cell::RefCell::new(controller::App::new(win.as_weak(), true)));
    app.borrow_mut().start_social();
    if let Some(l) = listener {
        let send = app.borrow().sender();
        instance::serve(l, move || send(controller::Msg::ShowWindow));
    }
    let _timer = ui::wire(&win, &app);
    win.global::<Social>().set_open(true);
    // Started at login: stay in the tray, if there is one to come back from.
    let hidden = minimized && app.borrow().tray.is_some();
    // The size and state the window had last time.
    {
        let a = app.borrow();
        let s = &a.cfg.settings;
        if let Some((w, h)) = ui::saved_window_size(s) {
            win.window().set_size(slint::LogicalSize::new(w as f32, h as f32));
        }
        if s.window_maximized {
            win.window().set_maximized(true);
        }
    }
    if !hidden {
        win.show()?;
    }
    // Closing the window may only hide it (tray); the app ends when something asks the loop to quit.
    slint::run_event_loop_until_quit()?;
    instance::release();
    win.hide()
}

/// Opens the window with chat events already applied and no network, for previews and screenshots.
pub fn run_preview(events: Vec<bnet_core::social::Event>) -> Result<(), slint::PlatformError> {
    select_backend()?;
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
    // For screenshots: `BNET_CLIENT_PREVIEW_POPOUT=1` opens the Chats and Groups window, `BNET_CLIENT_PREVIEW_TABS=<page>` visits that tab (1 shop, 2 news) and comes back.
    let weak = win.as_weak();
    if std::env::var_os("BNET_CLIENT_PREVIEW_POPOUT").is_some() {
        slint::Timer::single_shot(std::time::Duration::from_secs(2), move || {
            if let Some(w) = weak.upgrade() {
                w.global::<Social>().invoke_toggle_chats();
            }
        });
    }
    let weak = win.as_weak();
    if let Some(page) = std::env::var("BNET_CLIENT_PREVIEW_TABS").ok().and_then(|v| v.parse::<i32>().ok()) {
        slint::Timer::single_shot(std::time::Duration::from_secs(2), {
            let weak = weak.clone();
            move || weak.upgrade().iter().for_each(|w| w.set_nav_page(page))
        });
        slint::Timer::single_shot(std::time::Duration::from_secs(14), move || weak.upgrade().iter().for_each(|w| w.set_nav_page(0)));
    }
    // `BNET_CLIENT_PREVIEW_RUNNING=1` shows the page of a game that is running (Play turns into Close Game).
    if std::env::var_os("BNET_CLIENT_PREVIEW_RUNNING").is_some() {
        let copy = controller::GameCopy { started_as: Some(bnet_core::launch::NO_ACCOUNT.into()), ..Default::default() };
        app.borrow_mut().states.entry("wow".into()).or_default().copies.push(copy);
    }
    win.show()?;
    slint::run_event_loop_until_quit()?;
    win.hide()
}

/// Keeps a record of any crash next to the other state files, so it can be reported.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let dir = bnet_core::login::logs_dir();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let _ = writeln!(f, "{info}\n{}\n", std::backtrace::Backtrace::force_capture());
        }
        default(info);
    }));
}
