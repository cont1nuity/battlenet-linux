//! A web page drawn off screen and streamed to the launcher, which shows it inside its own window.
//!
//! The launcher cannot host a native web view on every desktop (Wayland has no embedding), so the page is
//! rendered here and sent as pictures; the launcher sends the mouse and keyboard back.
//!
//! Standard input takes one command per line; standard output carries `T <kind> <len>` text messages and
//! `F <width> <height> <len>` frames (raw BGRA, as cairo draws them; the page is opaque), each header line followed by `len` bytes.
//!
//! Environment: `BNET_CLIENT_LOGIN_DATA` is the profile directory shared with the login window, `BNET_CLIENT_WEB_ST` the first
//! account login ticket, which the login service takes in place of a password, as for the official launcher's shop.
//! A ticket works once; after using it the helper writes `T ticket need` and the launcher answers with `ticket <value>`.
//! `BNET_CLIENT_WEB_GPU=1` turns on WebKit's accelerated drawing, which can be much lighter on the processor but shows black
//! pages on some setups.
use gdk::prelude::*;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::io::{BufRead, Write};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use webkit2gtk::{
    CookieManagerExt, CookiePersistentStorage, HardwareAccelerationPolicy, LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt, PolicyDecisionExt, PolicyDecisionType, SettingsExt, URIRequest, URIRequestExt,
    UserContentInjectedFrames, UserContentManagerExt, UserStyleLevel, UserStyleSheet, WebContext, WebView, WebViewExt, WebsiteDataManager, WebsiteDataManagerExt,
};

/// What the official launcher's browser calls itself; with it the shop starts the sign-in the launcher answers.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Battle.net/2.54.2.18141 (retail) Chrome/108.0.5359.125 Safari/537.36";

#[derive(Debug)]
enum Cmd {
    Size(i32, i32, f64),
    Go(String),
    Back,
    Forward,
    Reload,
    Button { down: bool, x: f64, y: f64, button: u32, state: u32 },
    Motion { x: f64, y: f64, state: u32 },
    Scroll { x: f64, y: f64, dx: f64, dy: f64, state: u32 },
    Key { down: bool, keyval: u32, state: u32 },
    Focus(bool),
    Quit,
    /// The embedded window may appear.
    Show,
    /// A new login ticket for the next sign-in.
    Ticket(String),
}

fn parse(line: &str) -> Option<Cmd> {
    let mut p = line.split_whitespace();
    let f = |s: Option<&str>| s?.parse::<f64>().ok();
    let u = |s: Option<&str>| s?.parse::<u32>().ok();
    Some(match p.next()? {
        "size" => Cmd::Size(f(p.next())? as i32, f(p.next())? as i32, f(p.next()).unwrap_or(1.0)),
        "go" => Cmd::Go(line.strip_prefix("go ")?.trim().to_string()),
        "back" => Cmd::Back,
        "forward" => Cmd::Forward,
        "reload" => Cmd::Reload,
        "down" | "up" => {
            let down = line.starts_with("down");
            Cmd::Button { down, x: f(p.next())?, y: f(p.next())?, button: u(p.next())?, state: u(p.next()).unwrap_or(0) }
        }
        "move" => Cmd::Motion { x: f(p.next())?, y: f(p.next())?, state: u(p.next()).unwrap_or(0) },
        "scroll" => Cmd::Scroll { x: f(p.next())?, y: f(p.next())?, dx: f(p.next())?, dy: f(p.next())?, state: u(p.next()).unwrap_or(0) },
        "keydown" | "keyup" => Cmd::Key { down: line.starts_with("keydown"), keyval: u(p.next())?, state: u(p.next()).unwrap_or(0) },
        "focus" => Cmd::Focus(p.next()? == "1"),
        "quit" => Cmd::Quit,
        "show" => Cmd::Show,
        "ticket" => Cmd::Ticket(p.next()?.to_string()),
        _ => return None,
    })
}

/// A page of Blizzard's login service, the only place the launcher's ticket is shown.
fn login_page(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == "account.battle.net" || h.ends_with(".account.battle.net")) && u.path().starts_with("/login/")
}

/// The headers with which the launcher asks the login service to sign its pages in with the session ticket.
const SSO_HEADERS: [(&str, &str); 2] = [("x-bnet-sso", "true"), ("x-bnet-sso-redirect", "true")];

/// WebKit drops session cookies on exit, and the sign-in lives in them: give them an expiry so the next start is still signed in.
fn keep_session(view: &WebView) {
    let Some(uri) = view.uri().map(|u| u.to_string()) else { return };
    let Some(host) = url::Url::parse(&uri).ok().and_then(|u| u.host_str().map(str::to_string)) else { return };
    if !(host == "battle.net" || host.ends_with(".battle.net")) {
        return;
    }
    let Some(cm) = view.website_data_manager().and_then(|m| m.cookie_manager()) else { return };
    let cm2 = cm.clone();
    cm.cookies(&uri, None::<&gtk::gio::Cancellable>, move |res| {
        for mut c in res.unwrap_or_default() {
            if c.expires().is_none() {
                c.set_max_age(30 * 24 * 3600);
                cm2.add_cookie(&mut c, None::<&gtk::gio::Cancellable>, |_| {});
            }
        }
    });
}

fn send(kind: &str, payload: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "T {kind} {}", payload.len());
    let _ = out.write_all(payload.as_bytes());
    let _ = out.flush();
}

fn send_frame(w: i32, h: i32, rgba: &[u8]) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "F {w} {h} {}", rgba.len());
    let _ = out.write_all(rgba);
    let _ = out.flush();
}

fn now_ms() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

/// A GDK event of `ty`, aimed at `win`, from `dev`; the caller fills in the rest through the raw struct.
fn event(ty: gdk::EventType, win: &gdk::Window, dev: &gdk::Device) -> gdk::Event {
    let mut ev = gdk::Event::new(ty);
    ev.set_device(Some(dev));
    // SAFETY: a fresh event nobody else holds; the window reference moves into it and is released with it.
    unsafe {
        let p = glib::translate::ToGlibPtr::<*const gdk_sys::GdkEvent>::to_glib_none(&ev).0 as *mut gdk_sys::GdkEvent;
        (*p).any.window = glib::translate::ToGlibPtr::<*mut gdk_sys::GdkWindow>::to_glib_full(win);
        (*p).any.send_event = 1;
    }
    ev
}

fn raw(ev: &gdk::Event) -> *mut gdk_sys::GdkEvent {
    glib::translate::ToGlibPtr::<*const gdk_sys::GdkEvent>::to_glib_none(ev).0 as *mut gdk_sys::GdkEvent
}

fn main() {
    // The AppImage's WebKit looks for its helper processes relative to the working directory (see packaging/appimage).
    if let Some(dir) = std::env::var_os("APPDIR") {
        let _ = std::env::set_current_dir(std::path::Path::new(&dir).join("usr"));
    }
    let embed = std::env::var_os("BNET_CLIENT_WEB_EMBED").is_some();
    // Software drawing: the pictures are read back anyway, and it avoids black frames from a missing GPU surface.
    // SAFETY: nothing else runs yet.
    unsafe {
        // Drawn into a window of its own the page is composited by the graphics card; only the picture mode needs software.
        if std::env::var_os("BNET_CLIENT_WEB_GPU").is_none() && std::env::var_os("BNET_CLIENT_WEB_EMBED").is_none() {
            std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
        }
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    let start_url = std::env::args().nth(1).unwrap_or_else(|| "about:blank".into());
    gtk::init().expect("gtk");

    let mut builder = WebContext::builder();
    let manager;
    if let Some(dir) = std::env::var_os("BNET_CLIENT_LOGIN_DATA").map(std::path::PathBuf::from) {
        manager = WebsiteDataManager::builder().base_cache_directory(dir.to_string_lossy()).base_data_directory(dir.to_string_lossy()).build();
        if let Some(cookies) = manager.cookie_manager() {
            cookies.set_persistent_storage(&dir.join("cookies").to_string_lossy(), CookiePersistentStorage::Text);
        }
        builder = builder.website_data_manager(&manager);
    }
    let context: WebContext = builder.build();
    let view = WebView::with_context(&context);
    if let Some(s) = WebViewExt::settings(&view) {
        if !embed {
            s.set_hardware_acceleration_policy(if std::env::var_os("BNET_CLIENT_WEB_GPU").is_some() { HardwareAccelerationPolicy::Always } else { HardwareAccelerationPolicy::Never });
        }
        // In picture mode the page jumps at once: every animation step would be a full repaint, and the queue of them lags.
        s.set_enable_smooth_scrolling(embed);
        // Without a ticket to sign in with, the pages are better off as an ordinary browser, where the user can log in.
        if std::env::var_os("BNET_CLIENT_WEB_ST").is_some_and(|t| !t.is_empty()) {
            s.set_user_agent(Some(USER_AGENT));
        }
    }

    // The news site has its own top bar, which the launcher's tabs make redundant, and a row of featured cards that does not
    // scale down with the launcher's window; the list below it does.
    // No allow list: no other page has such an element.
    if let Some(content) = view.user_content_manager() {
        content.add_style_sheet(&UserStyleSheet::new(
            "blz-nav, blz-news-featured-cards { display: none !important; }",
            UserContentInjectedFrames::TopFrame,
            UserStyleLevel::User,
            &[],
            &[],
        ));
    }

    // Embedded, the page lives in a window the launcher moves into its own (see `embed` in the launcher).
    let popup = embed.then(|| {
        let w = gtk::Window::new(gtk::WindowType::Popup);
        w.set_default_size(800, 600);
        w.add(&view);
        w.realize();
        if let Some(x) = w.window().and_then(|g| g.downcast::<gdkx11::X11Window>().ok()) {
            send("xid", &x.xid().to_string());
        }
        w
    });
    let offscreen = (!embed).then(|| {
        let o = gtk::OffscreenWindow::new();
        o.set_default_size(1000, 700);
        o.add(&view);
        o.show_all();
        o
    });

    let dirty = Rc::new(Cell::new(true));
    let prev_frame: Rc<RefCell<Vec<u8>>> = Rc::default();
    let last_frame_at = Rc::new(Cell::new(0i64));
    {
        let dirty = dirty.clone();
        view.connect_draw(move |_, _| {
            dirty.set(true);
            glib::Propagation::Proceed
        });
    }
    view.connect_title_notify(|v| send("title", &v.title().map(|t| t.to_string()).unwrap_or_default()));
    view.connect_uri_notify(|v| send("url", &v.uri().map(|t| t.to_string()).unwrap_or_default()));
    view.connect_load_changed(|v, ev| {
        send("loading", if matches!(ev, LoadEvent::Finished) { "0" } else { "1" });
        send("nav", &format!("{} {}", u8::from(v.can_go_back()), u8::from(v.can_go_forward())));
        if matches!(ev, LoadEvent::Finished) {
            keep_session(v);
        }
    });
    // New windows (links that want one, payment pop-ups) open in the same view.
    view.connect_create(|v, action| {
        if let Some(uri) = action.clone().request().and_then(|r| r.uri()) {
            v.load_uri(&uri);
        }
        None
    });
    let ticket_cell: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(std::env::var("BNET_CLIENT_WEB_ST").ok().filter(|t| !t.is_empty())));
    {
        // Tickets work once: a used one is asked for again, and the launcher sends the next with `ticket`.
        let ticket = ticket_cell.clone();
        // Requests sent with the headers come back through this hook once more and must pass.
        let sent: RefCell<std::collections::HashSet<String>> = RefCell::default();
        view.connect_decide_policy(move |v, decision, kind| {
            if let PolicyDecisionType::NavigationAction = kind
                && let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>()
                && let Some(uri) = nav.navigation_action().and_then(|a| a.request()).and_then(|r| r.uri())
                && login_page(&uri)
                && !sent.borrow().contains(uri.as_str())
                && let Some(st) = ticket.borrow_mut().take()
            {
                sent.borrow_mut().insert(uri.to_string());
                send("ticket", "need");
                decision.ignore();
                let req = URIRequest::new(&uri);
                if let Some(headers) = req.http_headers() {
                    for (k, val) in SSO_HEADERS {
                        headers.append(k, val);
                    }
                    headers.append("x-token", &st);
                }
                v.load_request(&req);
                return true;
            }
            false
        });
    }
    view.load_uri(&start_url);

    let (tx, rx) = mpsc::channel::<Cmd>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if let Some(c) = parse(&line) {
                let quit = matches!(c, Cmd::Quit);
                let _ = tx.send(c);
                if quit {
                    return;
                }
            }
        }
        let _ = tx.send(Cmd::Quit);
    });

    if let Some(popup) = popup {
        glib::timeout_add_local(Duration::from_millis(4), {
            let (view, ticket) = (view.clone(), ticket_cell.clone());
            move || {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Cmd::Ticket(t) => *ticket.borrow_mut() = Some(t),
                        Cmd::Show => {
                            popup.show_all();
                            // The launcher's window holds the keyboard focus, so this one never hears about it: tell the page it has it.
                            let keyboard = gdk::Display::default().and_then(|d| d.default_seat()).and_then(|s| s.keyboard());
                            if let (Some(win), Some(kb)) = (popup.window(), keyboard) {
                                let ev = event(gdk::EventType::FocusChange, &win, &kb);
                                // SAFETY: a focus event just made here.
                                unsafe { (*raw(&ev)).focus_change.in_ = 1 };
                                popup.event(&ev);
                            }
                            view.grab_focus();
                        }
                        // Its size is the launcher's to set; the window follows it by itself.
                        Cmd::Size(..) => {}
                        Cmd::Go(u) => view.load_uri(&u),
                        Cmd::Back => view.go_back(),
                        Cmd::Forward => view.go_forward(),
                        Cmd::Reload => view.reload(),
                        Cmd::Quit => {
                            gtk::main_quit();
                            return glib::ControlFlow::Break;
                        }
                        // The pointer and keys reach the window directly.
                        _ => {}
                    }
                }
                glib::ControlFlow::Continue
            }
        });
        gtk::main();
        return;
    }
    let offscreen = offscreen.expect("picture mode has an off-screen window");
    let display = gdk::Display::default().expect("display");
    let pointer = display.default_seat().and_then(|s| s.pointer());
    let keyboard = display.default_seat().and_then(|s| s.keyboard());
    let scale = Rc::new(Cell::new(1.0f64));
    let last_size = Rc::new(RefCell::new((0, 0)));

    let (view2, offscreen2, dirty2, scale2, last2) = (view.clone(), offscreen.clone(), dirty.clone(), scale.clone(), last_size.clone());
    let ticket2 = ticket_cell.clone();
    let (prev2, at2) = (prev_frame.clone(), last_frame_at.clone());
    glib::timeout_add_local(Duration::from_millis(4), move || {
        let view = &view2;
        while let Ok(cmd) = rx.try_recv() {
            let (Some(pointer), Some(keyboard)) = (pointer.as_ref(), keyboard.as_ref()) else { continue };
            let Some(win) = view.window() else {
                if let Cmd::Size(w, h, s) = cmd {
                    scale2.set(s);
                    offscreen2.set_default_size(w, h);
                    offscreen2.resize(w, h);
                }
                continue;
            };
            let s = scale2.get();
            match cmd {
                Cmd::Ticket(t) => *ticket2.borrow_mut() = Some(t),
                Cmd::Show => {}
                Cmd::Quit => {
                    gtk::main_quit();
                    return glib::ControlFlow::Break;
                }
                Cmd::Size(w, h, sc) => {
                    scale2.set(sc);
                    view.set_zoom_level(sc);
                    offscreen2.set_default_size(w, h);
                    offscreen2.resize(w, h);
                    dirty2.set(true);
                }
                Cmd::Go(u) => view.load_uri(&u),
                Cmd::Back => view.go_back(),
                Cmd::Forward => view.go_forward(),
                Cmd::Reload => view.reload(),
                Cmd::Focus(on) => {
                    let ev = event(gdk::EventType::FocusChange, &win, keyboard);
                    // SAFETY: `ev` is a focus event just made here.
                    unsafe { (*raw(&ev)).focus_change.in_ = i16::from(on) };
                    if on {
                        view.grab_focus();
                    }
                    view.event(&ev);
                }
                Cmd::Motion { x, y, state } => {
                    let ev = event(gdk::EventType::MotionNotify, &win, pointer);
                    // SAFETY: a motion event just made here.
                    unsafe {
                        let m = &mut (*raw(&ev)).motion;
                        (m.time, m.x, m.y, m.state, m.x_root, m.y_root) = (now_ms(), x * s, y * s, state, x * s, y * s);
                    }
                    view.event(&ev);
                }
                Cmd::Button { down, x, y, button, state } => {
                    if down {
                        view.grab_focus();
                    }
                    let ev = event(if down { gdk::EventType::ButtonPress } else { gdk::EventType::ButtonRelease }, &win, pointer);
                    // SAFETY: a button event just made here.
                    unsafe {
                        let b = &mut (*raw(&ev)).button;
                        (b.time, b.x, b.y, b.state, b.button, b.x_root, b.y_root) = (now_ms(), x * s, y * s, state, button, x * s, y * s);
                    }
                    view.event(&ev);
                }
                Cmd::Scroll { x, y, dx, dy, state } => {
                    let ev = event(gdk::EventType::Scroll, &win, pointer);
                    // SAFETY: a scroll event just made here.
                    unsafe {
                        let c = &mut (*raw(&ev)).scroll;
                        c.time = now_ms();
                        c.x = x * s;
                        c.y = y * s;
                        c.state = state;
                        c.direction = gdk_sys::GDK_SCROLL_SMOOTH;
                        c.delta_x = dx;
                        c.delta_y = dy;
                        c.x_root = x * s;
                        c.y_root = y * s;
                    }
                    view.event(&ev);
                }
                Cmd::Key { down, keyval, state } => {
                    let ev = event(if down { gdk::EventType::KeyPress } else { gdk::EventType::KeyRelease }, &win, keyboard);
                    let code = gdk::Keymap::for_display(&display_of(view)).and_then(|k| k.entries_for_keyval(keyval).into_iter().next()).map_or(0, |k| k.keycode() as u16);
                    // SAFETY: a key event just made here; `string` stays null, WebKit reads the key value.
                    unsafe {
                        let k = &mut (*raw(&ev)).key;
                        (k.time, k.state, k.keyval, k.hardware_keycode, k.length) = (now_ms(), state, keyval, code, 0);
                    }
                    view.event(&ev);
                }
            }
        }
        // A frame when something was drawn; the size is whatever the window has settled on.
        // At most about 120 pictures a second, and none that equal the last one.
        let now = glib::monotonic_time();
        if now - at2.get() >= 8_000
            && dirty2.replace(false)
            && let Some(surface) = offscreen2.surface()
            && let Some(img) = copy_surface(&surface)
        {
            at2.set(now);
            let t_start = std::time::Instant::now();
            let (w, h, stride) = (img.width(), img.height(), img.stride() as usize);
            let mut changed = false;
            let mut pixels: Vec<u8> = Vec::with_capacity(w as usize * h as usize * 4);
            let _ = img.with_data(|data| {
                for row in 0..h as usize {
                    pixels.extend_from_slice(&data[row * stride..row * stride + w as usize * 4]);
                }
            });
            if pixels.len() == w as usize * h as usize * 4 {
                let mut prev = prev2.borrow_mut();
                if prev.len() != pixels.len() || prev[..] != pixels[..] {
                    changed = true;
                    *prev = pixels;
                }
            }
            if changed {
                *last2.borrow_mut() = (w, h);
                send_frame(w, h, &prev2.borrow());
                if std::env::var_os("BNET_CLIENT_WEB_STATS").is_some() {
                    eprintln!("frame {w}x{h}: {:?}", t_start.elapsed());
                }
            }
        }
        glib::ControlFlow::Continue
    });

    gtk::main();
}

/// The window's picture as a plain memory image: the off-screen surface may live in the display server.
fn copy_surface(surface: &cairo::Surface) -> Option<cairo::ImageSurface> {
    if let Ok(img) = cairo::ImageSurface::try_from(surface.clone()) {
        return Some(img);
    }
    let (w, h) = {
        let ext = cairo::Context::new(surface).ok()?.clip_extents().ok()?;
        ((ext.2 - ext.0).ceil() as i32, (ext.3 - ext.1).ceil() as i32)
    };
    let img = cairo::ImageSurface::create(cairo::Format::ARgb32, w.max(1), h.max(1)).ok()?;
    {
        let cx = cairo::Context::new(&img).ok()?;
        cx.set_source_surface(surface, 0.0, 0.0).ok()?;
        cx.set_operator(cairo::Operator::Source);
        cx.paint().ok()?;
    }
    img.flush();
    Some(img)
}

fn display_of(view: &WebView) -> gdk::Display {
    view.display()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ticket_is_shown_only_to_pages_of_the_login_service() {
        assert!(login_page("https://eu.account.battle.net/login/en-us/?ref=x"));
        assert!(login_page("https://account.battle.net/login/sso/success?AT=1"));
        assert!(!login_page("https://eu.account.battle.net.evil.example/login/en-us/"));
        assert!(!login_page("http://eu.account.battle.net/login/en-us/"));
        assert!(!login_page("https://eu.account.battle.net/overview"));
        assert!(!login_page("https://eu.shop.battle.net/login/"));
        assert!(!login_page("https://notaccount.battle.net/login/"));
    }

    #[test]
    fn commands_are_read_from_lines() {
        assert!(matches!(parse("size 800 500 1.5"), Some(Cmd::Size(800, 500, s)) if s == 1.5));
        assert!(matches!(parse("go https://a.example/x y"), Some(Cmd::Go(u)) if u == "https://a.example/x y"));
        assert!(matches!(parse("down 10 20 1 0"), Some(Cmd::Button { down: true, button: 1, .. })));
        assert!(matches!(parse("keyup 65 4"), Some(Cmd::Key { down: false, keyval: 65, state: 4 })));
        assert!(parse("nonsense").is_none() && parse("move 1").is_none());
    }
}
