//! Opens Blizzard's login page in a webview and prints the final `http://localhost:0/?ST=...` address.
//!
//! No browser can open that address (port 0 is restricted), so it is caught as a navigation here,
//! the same way the official client's embedded browser does.
use bnet_client_webproto::{LOGIN_HEADERS, USER_AGENT};
use std::io::Write;
use std::sync::OnceLock;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::unix::WindowExtUnix;
use tao::window::{ResizeDirection, WindowBuilder};
use webkit2gtk::gio::Cancellable;
use gtk::prelude::*;
use webkit2gtk::{CookieManagerExt, LoadEvent, SettingsExt, WebViewExt, WebsiteDataManagerExt};
use wry::{NewWindowResponse, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix};

#[derive(Debug)]
enum Ui {
    Done,
}

static LOG: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Diagnostic trail for failed logins. URLs are cut at the query string, so no token is ever written.
fn log(msg: &str) {
    let file = LOG.get().and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    if let Some(mut f) = file {
        let _ = writeln!(f, "{msg}");
    }
}

fn safe(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or("")
}

fn is_callback(url: &str) -> bool {
    url.starts_with("http://localhost:0/") || url.starts_with("http://localhost:0?")
}

/// Blizzard's own sites, which are asked the way the official client asks them.
fn blizzard(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    u.scheme() == "https" && u.host_str().is_some_and(|h| ["battle.net", "battlenet.com.cn", "blizzard.com"].iter().any(|d| h.strip_suffix(d).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))))
}

/// What the official client's login window sends with the page it opens.
fn login_headers(device: Option<String>) -> wry::http::HeaderMap {
    use wry::http::{HeaderMap, HeaderName, HeaderValue};
    let mut headers: HeaderMap = LOGIN_HEADERS.iter().map(|(k, v)| (HeaderName::from_static(k), HeaderValue::from_static(v))).collect();
    if let Some(v) = device.and_then(|d| HeaderValue::from_str(&d).ok()) {
        headers.insert("device-id", v);
    }
    headers
}

/// WebKit does not save session cookies, and the login lives in them. Give them an expiry so the next window
/// (the service's periodic security check) still sees the logged-in session and can pass without asking again.
fn keep_session(wk: &webkit2gtk::WebView) {
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ONCE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(cm) = wk.website_data_manager().and_then(|m| m.cookie_manager()) else { return };
    let here = wk.uri().map(|u| u.to_string()).unwrap_or_default();
    // The login cookies are on the /login path, which the site's front page address does not reach.
    let mut uris: Vec<String> = [
        "https://account.battle.net/",
        "https://eu.account.battle.net/",
        "https://us.account.battle.net/",
        "https://eu.battle.net/",
        "https://battle.net/",
        "https://account.battle.net/login/",
        "https://eu.battle.net/login/",
        "https://us.battle.net/login/",
        "https://battle.net/login/",
    ]
    .map(String::from)
    .into();
    uris.push(here);
    for uri in uris {
        let cm2 = cm.clone();
        let shown = safe(&uri).to_string();
        cm.cookies(&uri, None::<&Cancellable>, move |res| {
            let mut list = res.unwrap_or_default();
            let session = list.iter_mut().filter_map(|c| c.expires()).count();
            log(&format!("cookies for {shown}: {} ({} session)", list.len(), list.len() - session));
            for mut c in list {
                if c.expires().is_none() {
                    c.set_max_age(30 * 24 * 3600);
                    cm2.add_cookie(&mut c, None::<&Cancellable>, |_| {});
                }
            }
        });
    }
}

/// Which resize handle of a window the pointer is on, if any, and the cursor that goes with it.
fn resize_edge(x: f64, y: f64, w: f64, h: f64, grip: f64) -> Option<(ResizeDirection, &'static str)> {
    let (l, r, t, b) = (x < grip, x > w - grip, y < grip, y > h - grip);
    Some(match (l, r, t, b) {
        (true, _, true, _) => (ResizeDirection::NorthWest, "nw-resize"),
        (_, true, true, _) => (ResizeDirection::NorthEast, "ne-resize"),
        (true, _, _, true) => (ResizeDirection::SouthWest, "sw-resize"),
        (_, true, _, true) => (ResizeDirection::SouthEast, "se-resize"),
        (true, ..) => (ResizeDirection::West, "w-resize"),
        (_, true, ..) => (ResizeDirection::East, "e-resize"),
        (_, _, true, _) => (ResizeDirection::North, "n-resize"),
        (.., true) => (ResizeDirection::South, "s-resize"),
        _ => return None,
    })
}

const GRIP: f64 = 6.0;

/// The window's own title bar: the page's address (so it can be checked), then minimize, maximize and close,
/// plus drag and resize handling because the window has no frame of its own.
fn chrome(window: &std::rc::Rc<tao::window::Window>, vbox: &gtk::Box, title: &str) -> gtk::Label {
    let css = gtk::CssProvider::new();
    let _ = css.load_from_data(
        b"window, #bnet-client-root { background: #0b0e14; }
          #bnet-client-head { background: #0b0e14; padding: 4px 4px 6px 6px; }
          #bnet-client-head label { color: #e6e9ef; font-weight: 700; }
          #bnet-client-head #bnet-client-url { background: #151a24; color: #cfd6e4; font-weight: 400; border: 1px solid #232a38; border-radius: 4px; padding: 5px 8px; min-height: 0; }
          #bnet-client-head button { background: transparent; border: none; border-radius: 0; box-shadow: none; padding: 0; min-width: 46px; min-height: 32px; color: #e6e9ef; }
          #bnet-client-head button:hover { background: rgba(255,255,255,0.08); }
          #bnet-client-head button#bnet-client-close:hover { background: #c42b1c; }",
    );
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(&screen, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    vbox.set_widget_name("bnet-client-root");
    vbox.set_border_width(GRIP as u32);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header.set_widget_name("bnet-client-head");
    let name = gtk::Label::new(Some(title));
    // A label, not an entry: the address is only there to be read, it must not take focus or a click.
    let url = gtk::Label::new(None);
    url.set_widget_name("bnet-client-url");
    url.set_xalign(0.0);
    url.set_ellipsize(gtk::pango::EllipsizeMode::End);
    url.set_hexpand(true);
    let lock = gtk::Image::from_icon_name(Some("channel-secure-symbolic"), gtk::IconSize::Menu);
    lock.set_widget_name("bnet-client-lock");
    let button = |icon: &str, id: &str| {
        let b = gtk::Button::new();
        b.set_widget_name(id);
        b.set_relief(gtk::ReliefStyle::None);
        b.set_can_focus(false);
        b.set_image(Some(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Menu)));
        b
    };
    let (min, max, close) = (button("window-minimize-symbolic", "bnet-client-min"), button("window-maximize-symbolic", "bnet-client-max"), button("window-close-symbolic", "bnet-client-close"));
    let w = window.clone();
    min.connect_clicked(move |_| w.set_minimized(true));
    let w = window.clone();
    max.connect_clicked(move |_| w.set_maximized(!w.is_maximized()));
    close.connect_clicked(|_| finish(CLOSED_BY_USER, "window close requested"));
    header.pack_start(&name, false, false, 8);
    header.pack_start(&lock, false, false, 0);
    header.pack_start(&url, true, true, 0);
    for b in [&min, &max, &close] {
        header.pack_start(b, false, false, 0);
    }
    // Dragging the empty parts of the bar moves the window; a double click maximizes it.
    let drag = gtk::EventBox::new();
    drag.add(&header);
    let w = window.clone();
    drag.connect_button_press_event(move |_, ev| {
        if ev.button() == 1 {
            if ev.event_type() == gtk::gdk::EventType::DoubleButtonPress {
                w.set_maximized(!w.is_maximized());
            } else {
                let _ = w.drag_window();
            }
        }
        glib_stop()
    });
    vbox.pack_start(&drag, false, false, 0);
    // Widgets added after the window exists stay hidden until shown.
    drag.show_all();

    // The frame around the page is the resize handle: the page and the bar cover everything inside it.
    let top = window.gtk_window();
    top.add_events(gtk::gdk::EventMask::POINTER_MOTION_MASK | gtk::gdk::EventMask::BUTTON_PRESS_MASK);
    let w = window.clone();
    top.connect_motion_notify_event(move |t, ev| {
        let (x, y) = ev.position();
        let (tw, th) = (f64::from(t.allocated_width()), f64::from(t.allocated_height()));
        let name = if w.is_maximized() { None } else { resize_edge(x, y, tw, th, GRIP).map(|e| e.1) };
        if let Some(win) = t.window() {
            win.set_cursor(name.and_then(|n| gtk::gdk::Cursor::from_name(&win.display(), n)).as_ref());
        }
        glib_stop()
    });
    let w = window.clone();
    top.connect_button_press_event(move |t, ev| {
        if ev.button() == 1 && !w.is_maximized() {
            let (x, y) = ev.position();
            if let Some((dir, _)) = resize_edge(x, y, f64::from(t.allocated_width()), f64::from(t.allocated_height()), GRIP) {
                let _ = w.drag_resize_window(dir);
            }
        }
        glib_stop()
    });
    url
}

/// The Battle.net icon on the window: the one the launcher saved from the real client, else the plain logo.
fn set_icon(window: &tao::window::Window) {
    use gtk::gdk_pixbuf::{Pixbuf, PixbufLoader};
    use gtk::prelude::{GtkWindowExt, PixbufLoaderExt};
    let data_home = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")));
    let saved = data_home.map(|d| d.join("icons/hicolor/256x256/apps/bnet-client.png")).and_then(|p| Pixbuf::from_file(p).ok());
    let logo = || {
        let loader = PixbufLoader::with_type("svg").ok()?;
        loader.write(include_bytes!("../../../docs/logo.svg")).ok()?;
        loader.close().ok()?;
        loader.pixbuf()
    };
    window.gtk_window().set_icon(saved.or_else(logo).as_ref());
}

/// Event handlers answer whether the event is dealt with; these never need the toolkit to go on with it.
fn glib_stop() -> gtk::glib::Propagation {
    gtk::glib::Propagation::Stop
}

/// Its own exit code: a toolkit that fails ends with 1 as well. The launcher (`login.rs`) knows it by this number.
const CLOSED_BY_USER: i32 = 4;

fn finish(code: i32, why: &str) -> ! {
    log(&format!("exit {code}: {why}"));
    std::process::exit(code)
}

fn main() {
    // The same program name as the launcher, so the window manager puts this window with it and shows its icon.
    gtk::glib::set_prgname(Some("bnet-client"));
    // The login page is plain: software drawing is fast enough, and it avoids the blank or black window some graphics
    // setups (NVIDIA, some Mesa and Wayland combinations) get from WebKit's GPU paths. `BNET_CLIENT_LOGIN_GPU=1` turns them back on.
    if std::env::var_os("BNET_CLIENT_LOGIN_GPU").is_none() {
        // SAFETY: nothing else runs yet.
        unsafe {
            std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
    // The AppImage's WebKit looks for its helper processes relative to the working directory (see packaging/appimage).
    if let Some(dir) = std::env::var_os("APPDIR") {
        let _ = std::env::set_current_dir(std::path::Path::new(&dir).join("usr"));
    }
    // The launcher closing (tray Exit, a crash) must not leave a window behind: leave once the parent is gone.
    let parent = std::os::unix::process::parent_id();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        if std::os::unix::process::parent_id() != parent {
            finish(1, "the launcher is gone");
        }
    });
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let silent = argv.iter().any(|a| a == "--silent");
    // Plain browsing of a Battle.net site (the shop): same cookies, nothing captured.
    let browse = argv.iter().any(|a| a == "--browse");
    let title = argv.iter().position(|a| a == "--title").and_then(|i| argv.get(i + 1)).cloned();
    let mut skip = false;
    let url = argv.iter().find(|a| {
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = a.as_str() == "--title";
        !a.starts_with("--")
    });
    let Some(url) = url.cloned() else {
        eprintln!("usage: bnet-client-login [--silent] [--browse [--title <text>]] <url>");
        std::process::exit(2);
    };
    if let Some(p) = std::env::var_os("BNET_CLIENT_LOGIN_LOG").map(std::path::PathBuf::from) {
        let _ = LOG.set(p);
    }
    log(&format!("start {}", safe(&url)));
    // The facts a report needs: which session, which backend, which WebKit.
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".into());
    // SAFETY: plain version getters.
    let (major, minor, micro) = unsafe { (webkit2gtk_sys::webkit_get_major_version(), webkit2gtk_sys::webkit_get_minor_version(), webkit2gtk_sys::webkit_get_micro_version()) };
    log(&format!(
        "webkit {major}.{minor}.{micro}, session {}, wayland {}, display {}, gdk backend {}, appimage {}, gpu paths {}",
        var("XDG_SESSION_TYPE"),
        var("WAYLAND_DISPLAY"),
        var("DISPLAY"),
        var("GDK_BACKEND"),
        std::env::var_os("APPDIR").is_some(),
        if std::env::var_os("BNET_CLIENT_LOGIN_GPU").is_some() { "on" } else { "off" },
    ));
    let event_loop = EventLoopBuilder::<Ui>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title(title.as_deref().unwrap_or("Log in to Battle.net"))
        .with_inner_size(if browse { tao::dpi::LogicalSize::new(1180.0, 820.0) } else { tao::dpi::LogicalSize::new(560.0, 780.0) })
        // A security check usually passes on the saved session; the window only shows up when it needs the user.
        .with_visible(!silent)
        .with_decorations(false)
        .build(&event_loop)
        .expect("window");
    let window = std::rc::Rc::new(window);
    let vbox = window.default_vbox().expect("gtk container");
    set_icon(&window);
    let address = chrome(&window, vbox, title.as_deref().unwrap_or("Battle.net"));
    address.set_text(&url);
    let report = move |u: &str| {
        log("callback address captured");
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{u}");
        let _ = out.flush();
        let _ = proxy.send_event(Ui::Done);
    };
    let (r1, r2, r3) = (report.clone(), report.clone(), report);
    // With a profile directory the browser session persists, so later security checks can pass on their own;
    // without one nothing from the login stays on disk.
    let profile = std::env::var_os("BNET_CLIENT_LOGIN_DATA").map(std::path::PathBuf::from);
    let mut context = wry::WebContext::new(profile.clone());
    let official = !browse && blizzard(&url);
    // The address first: setting it drops headers given before.
    let mut builder = WebViewBuilder::new_with_web_context(&mut context).with_url(&url);
    if official {
        builder = builder.with_user_agent(USER_AGENT).with_headers(login_headers(std::env::var("BNET_CLIENT_LOGIN_DEVICE").ok()));
    }
    let settings: std::rc::Rc<std::cell::OnceCell<webkit2gtk::Settings>> = Default::default();
    let nav_settings = settings.clone();
    let webview = builder
        .with_incognito(profile.is_none())
        // Script- and link-driven navigations.
        .with_navigation_handler(move |u| {
            log(&format!("navigate {}", safe(&u)));
            // Google, Apple and the others turn away a browser that is not the one it says it is.
            if let (true, Some(s)) = (official, nav_settings.get()) {
                s.set_user_agent(blizzard(&u).then_some(USER_AGENT));
            }
            if is_callback(&u) {
                r1(&u);
                return false;
            }
            true
        })
        .with_new_window_req_handler(move |u, _| {
            log(&format!("new-window request denied {}", safe(&u)));
            if browse && u.starts_with("https://") {
                let _ = std::process::Command::new("xdg-open").arg(&u).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
            }
            NewWindowResponse::Deny
        })
        .build_gtk(vbox)
        .expect("webview");
    // A server-side 302 skips the handler above: WebKit reports it as a redirect, then fails to load the address.
    let wk = webview.webview();
    if let Some(s) = webkit2gtk::WebViewExt::settings(&wk) {
        if std::env::var_os("BNET_CLIENT_LOGIN_GPU").is_none() {
            s.set_hardware_acceleration_policy(webkit2gtk::HardwareAccelerationPolicy::Never);
        }
        let _ = settings.set(s);
    }
    let shown = window.clone();
    wk.connect_uri_notify(move |w| {
        if let Some(u) = w.uri() {
            address.set_text(&u);
        }
    });
    wk.connect_load_changed(move |w, ev| {
        let uri = w.uri();
        let uri = uri.as_deref().unwrap_or("");
        log(&format!("load {ev:?} {}", safe(uri)));
        // A page that asks for something: let the user see it.
        if ev == LoadEvent::Finished && ["/password", "/authenticator", "/email", "/legal", "/login/en-us/", "/captcha"].iter().any(|p| safe(uri).ends_with(p)) {
            shown.set_visible(true);
        }
        if ev == LoadEvent::Redirected && is_callback(uri) {
            r2(uri);
        }
    });
    wk.connect_load_failed(move |_, _, failing, err| {
        log(&format!("load-failed {} ({err})", safe(failing)));
        if is_callback(failing) {
            r3(failing);
            return true;
        }
        false
    });
    wk.connect_close(|_| {
        log("page called window.close()");
        finish(1, "page closed itself");
    });
    wk.connect_web_process_terminated(|_, reason| {
        log(&format!("web process terminated: {reason:?}"));
        finish(3, "web process terminated");
    });
    if silent {
        // Nothing finished by itself: the page is waiting for the user.
        let shown = window.clone();
        webkit2gtk::glib::timeout_add_local_once(std::time::Duration::from_secs(12), move || {
            log("silent attempt timed out, showing the window");
            shown.set_visible(true);
        });
    }
    let wk_done = wk.clone();
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Ui::Done) => {
                if profile.is_some() {
                    keep_session(&wk_done);
                    // Let the cookie writes reach the profile before exiting.
                    webkit2gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1200), || finish(0, "token captured"));
                } else {
                    finish(0, "token captured")
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => finish(CLOSED_BY_USER, "window close requested"),
            Event::WindowEvent { event: WindowEvent::Destroyed, .. } => finish(1, "window destroyed"),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_blizzards_own_sites_get_the_official_headers() {
        for u in ["https://account.battle.net/login/en/login.app?app=app", "https://eu.account.battle.net/login/challenge/1", "https://account.battlenet.com.cn/login/en/"] {
            assert!(blizzard(u), "{u}");
        }
        for u in ["https://accounts.google.com/", "https://battle.net.example/login/", "https://notbattle.net/", "http://account.battle.net/login/", "http://localhost:0/?ST=x"] {
            assert!(!blizzard(u), "{u}");
        }
    }

    #[test]
    fn the_device_is_left_out_when_it_is_not_known() {
        let device = r#"{ "RGKY" : 1, "MAC" : 2 }"#;
        let h = login_headers(Some(device.into()));
        assert_eq!((h.len(), h["device-id"].to_str().unwrap(), h["x-bnet-sso"].to_str().unwrap()), (4, device, "false"));
        assert_eq!(login_headers(None).len(), 3);
        assert_eq!(login_headers(Some("a\nb".into())).len(), 3);
    }
}
