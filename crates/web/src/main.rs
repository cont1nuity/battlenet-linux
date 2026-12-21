//! A web page drawn on the graphics card and handed to the launcher, which shows it inside its own window.
//!
//! The launcher cannot host another program's window on Wayland, so this helper renders with WPE WebKit into dmabuf
//! buffers and passes them over a socket (see `bnet-client-webproto`); the launcher puts them on a subsurface, where the
//! compositor scrolls and composes them like any other window. Mouse and keyboard come back as one-line commands.
//!
//! Environment: `BNET_CLIENT_WEB_SOCKET` is the socket to the launcher, `BNET_CLIENT_WEB_DMABUF` the graphics card and
//! buffer formats the compositor takes, `BNET_CLIENT_LOGIN_DATA` the profile directory shared with the login window,
//! `BNET_CLIENT_WEB_ST` the first account login ticket, which the login service takes in place of a password, as for
//! the official launcher's shop. A ticket works once; after using it the helper sends the event `ticket` and the
//! launcher answers with `ticket <value>`.
mod input;
mod link;
mod platform;
mod readback;

use bnet_client_webproto::{self as proto, DMABUF_ENV, DmabufSupport, SOCKET_ENV, ToHelper};
use gio::prelude::SocketExtManual;
use glib::object::Cast;
use input::Cmd;
use std::cell::{Cell, RefCell};
use std::os::fd::{FromRawFd, OwnedFd};
use std::rc::Rc;
use wpe_platform::{DisplayExt, ToplevelExt, ViewExt};
use wpe_webkit::{
    CookiePersistentStorage, LoadEvent, NavigationPolicyDecision, NetworkSession, PolicyDecisionExt, PolicyDecisionType, Settings, URIRequest, UserContentInjectedFrames, UserContentManager, UserStyleLevel, UserStyleSheet, WebView, WebViewExt,
};

/// What the official launcher's browser calls itself; with it the shop starts the sign-in the launcher answers.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Battle.net/2.54.2.18141 (retail) Chrome/108.0.5359.125 Safari/537.36";

/// A page of Blizzard's login service, the only place the launcher's ticket is shown.
fn login_page(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == "account.battle.net" || h.ends_with(".account.battle.net")) && u.path().starts_with("/login/")
}

/// Pages of the sign-in chain: the shop's own sign-in, the OAuth hop and the login service. They get the official
/// launcher's user agent; every other page gets the browser's own. A page that sees the launcher in its user agent
/// takes it for the Battle.net app and hides its menu bar (and with it the menu), which is not what the launcher shows.
fn sign_in_url(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else { return false };
    let host = u.host_str().unwrap_or_default();
    let on = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    on("account.battle.net") || on("oauth.battle.net") || u.path().starts_with("/api/auth/")
}

/// The headers with which the launcher asks the login service to sign its pages in with the session ticket.
const SSO_HEADERS: [(&str, &str); 2] = [("x-bnet-sso", "true"), ("x-bnet-sso-redirect", "true")];

/// WebKit drops session cookies on exit, and the sign-in lives in them: give them an expiry so the next start is still signed in.
/// Done whenever the cookies change, for all of them: the ones that matter are on paths a page's own address does not reach.
fn keep_session(cm: &wpe_webkit::CookieManager) {
    let pending = Rc::new(Cell::new(false));
    cm.connect_changed(move |cm| {
        // A burst of Set-Cookie headers is one change to handle, a moment later.
        if pending.replace(true) {
            return;
        }
        let (cm, pending) = (cm.clone(), pending.clone());
        glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
            pending.set(false);
            let cm2 = cm.clone();
            cm.all_cookies(None::<&gio::Cancellable>, move |res| {
                for mut c in res.unwrap_or_default() {
                    if c.expires().is_some() {
                        continue;
                    }
                    c.set_max_age(30 * 24 * 3600);
                    cm2.add_cookie(&mut c, None::<&gio::Cancellable>, |_| {});
                }
            });
        });
    });
}

/// The buffer formats offered when nothing says what a compositor takes: the two 32-bit ones, as plain rows.
fn memory_formats() -> Vec<(u32, u64)> {
    [*b"XR24", *b"AR24"].into_iter().map(|f| (u32::from_le_bytes(f), 0)).collect()
}

/// The first graphics card render node this user may open.
fn render_node() -> Option<String> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri").ok()?.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"))).collect();
    nodes.sort();
    nodes.into_iter().find(|p| std::fs::File::open(p).is_ok()).map(|p| p.display().to_string())
}

fn main() {
    // The AppImage's WebKit looks for its helper processes relative to the working directory (see packaging/appimage).
    if let Some(dir) = std::env::var_os("APPDIR") {
        let _ = std::env::set_current_dir(std::path::Path::new(&dir).join("usr"));
    }
    let Some(fd) = std::env::var(SOCKET_ENV).ok().and_then(|v| v.parse::<i32>().ok()) else {
        eprintln!("bnet-client-web is started by the launcher");
        std::process::exit(2);
    };
    // SAFETY: the launcher passes this descriptor to us alone and nothing else here has opened it.
    let sock = unsafe { OwnedFd::from_raw_fd(fd) };
    // Either a graphics card and the formats the compositor takes, or "shm": no card, pages go over as plain memory.
    let mode = std::env::var(DMABUF_ENV).unwrap_or_default();
    // Memory mode: pages are drawn on a graphics card of this machine, in plain rows, and read back; with no card
    // they are drawn in memory.
    let memory_node = (mode == proto::SHM_MODE).then(render_node).flatten();
    link::set_memory(mode == proto::SHM_MODE, memory_node.as_deref());
    let support = if mode == proto::SHM_MODE {
        memory_node.map(|node| DmabufSupport { node, formats: memory_formats() })
    } else {
        let Some(support) = DmabufSupport::from_env(&mode) else {
            eprintln!("no graphics card to draw on");
            std::process::exit(2);
        };
        Some(support)
    };
    let Ok(reader) = sock.try_clone() else { std::process::exit(2) };
    link::init(sock);

    let display = platform::EmbedDisplay::new(support.as_ref());
    display.set_primary();
    // Without this WPE tells pages there is no mouse, and they behave as on a touch device (no hover, menus that do not open).
    display.set_available_input_devices(wpe_platform::AvailableInputDevices::MOUSE | wpe_platform::AvailableInputDevices::KEYBOARD);
    let toplevel = display.toplevel();

    // Shops and news: let WebKit give caches back early, and leave out what they do not use (the back/forward page
    // cache keeps whole pages alive; calls, cameras and encrypted video are not for here).
    let mut pressure = wpe_webkit::MemoryPressureSettings::new();
    pressure.set_memory_limit(768);
    pressure.set_conservative_threshold(0.25);
    pressure.set_strict_threshold(0.5);
    NetworkSession::set_memory_pressure_settings(&mut pressure);
    let context = wpe_webkit::WebContext::builder().memory_pressure_settings(&pressure).build();

    let session = match std::env::var_os("BNET_CLIENT_LOGIN_DATA").map(std::path::PathBuf::from) {
        Some(dir) => {
            // Its own folder: the login window keeps its cookies in the folder above, and two programs saving one cookie
            // file undo each other's changes, which signed the launcher out.
            let dir = dir.join("web");
            let _ = std::fs::create_dir_all(&dir);
            let dir = dir.to_string_lossy().into_owned();
            let s = NetworkSession::new(Some(&dir), Some(&dir));
            if let Some(cookies) = s.cookie_manager() {
                cookies.set_persistent_storage(&format!("{dir}/cookies"), CookiePersistentStorage::Text);
                keep_session(&cookies);
            }
            s
        }
        None => NetworkSession::new_ephemeral(),
    };

    let settings = Settings::new();
    settings.set_enable_smooth_scrolling(true);
    settings.set_enable_page_cache(false);
    settings.set_enable_webrtc(false);
    settings.set_enable_media_stream(false);
    settings.set_enable_encrypted_media(false);
    let settings_for_nav = settings.clone();
    let ticket_cell: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(std::env::var("BNET_CLIENT_WEB_ST").ok().filter(|t| !t.is_empty())));
    // Whether there is a ticket to sign in with: only then do the sign-in pages see the launcher's user agent; without
    // one the pages are better off as an ordinary browser, where the user can log in.
    let sso = Rc::new(Cell::new(ticket_cell.borrow().is_some()));

    // The news site has its own top bar, which the launcher's tabs make redundant, and a row of featured cards that does not
    // scale down with the launcher's window; the list below it does. Only there: other Battle.net sites have their own use for these.
    let content = UserContentManager::new();
    content.add_style_sheet(&UserStyleSheet::new("blz-nav, blz-news-featured-cards { display: none !important; }", UserContentInjectedFrames::TopFrame, UserStyleLevel::User, &["https://news.blizzard.com/*"], &[]));

    // The menu bar's "Download Battle.net": the launcher is that. (The ids are the nav's own; one is for the phone layout.)
    content.add_style_sheet(&UserStyleSheet::new("[id^=\"blz-nav-download-\"] { display: none !important; }", UserContentInjectedFrames::TopFrame, UserStyleLevel::User, &[], &[]));

    let web = WebView::builder().web_context(&context).display(&display).network_session(&session).settings(&settings).user_content_manager(&content).build();
    let Some(view) = web.wpe_view() else {
        eprintln!("the page has no view");
        std::process::exit(2);
    };
    view.set_toplevel(Some(&toplevel));
    // The launcher is dark: a page that has not painted yet should not flash white.
    web.set_background_color(&mut wpe_webkit::Color::new(14.0 / 255.0, 17.0 / 255.0, 23.0 / 255.0, 1.0));

    web.connect_title_notify(|v| link::event("title", &v.title().map(|t| t.to_string()).unwrap_or_default()));
    web.connect_uri_notify(|v| link::event("url", &v.uri().map(|t| t.to_string()).unwrap_or_default()));
    web.connect_load_changed(|v, ev| {
        link::event("loading", if matches!(ev, LoadEvent::Finished) { "0" } else { "1" });
        link::event("nav", &format!("{} {}", u8::from(v.can_go_back()), u8::from(v.can_go_forward())));
    });
    {
        // Tickets work once: a used one is asked for again, and the launcher sends the next with `ticket`.
        let ticket = ticket_cell.clone();
        let sso_nav = sso.clone();
        // Requests sent with the headers come back through this hook once more and must pass.
        let sent: RefCell<std::collections::HashSet<String>> = RefCell::default();
        web.connect_decide_policy(move |v, decision, kind| {
            let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() else { return false };
            let Some(uri) = nav.navigation_action().and_then(|mut a| a.request()).and_then(|r| r.uri()) else { return false };
            // Decided before the request goes out, redirects included.
            settings_for_nav.set_user_agent((sso_nav.get() && sign_in_url(&uri)).then_some(USER_AGENT));
            match kind {
                // New windows (links that want one, payment pop-ups) open in the same view.
                PolicyDecisionType::NewWindowAction => {
                    v.load_uri(&uri);
                    decision.ignore();
                    true
                }
                PolicyDecisionType::NavigationAction if login_page(&uri) && !sent.borrow().contains(&*uri) => {
                    let Some(st) = ticket.borrow_mut().take() else { return false };
                    sent.borrow_mut().insert(uri.to_string());
                    link::event("ticket", "need");
                    decision.ignore();
                    let req = URIRequest::new(&uri);
                    if let Some(headers) = req.http_headers() {
                        for (k, val) in SSO_HEADERS {
                            headers.append(k, val);
                        }
                        headers.append("x-token", &st);
                    }
                    v.load_request(&req);
                    true
                }
                _ => false,
            }
        });
    }

    toplevel.scale_changed(1.0);
    // The launcher's window is the active one; without this the page thinks its window has no focus.
    toplevel.state_changed(wpe_platform::ToplevelState::ACTIVE);
    toplevel.resized(800, 600);
    view.resized(800, 600);
    view.set_visible(true);
    view.map();
    view.focus_in();
    web.load_uri(&std::env::args().nth(1).unwrap_or_else(|| "about:blank".into()));

    let main_loop = glib::MainLoop::new(None, false);
    let quit = main_loop.clone();
    let loaded = Rc::new(Cell::new(false));
    let start_ok = loaded.clone();
    let Ok(socket) = gio::Socket::from_fd(reader.try_clone().expect("a descriptor can be duplicated")) else { std::process::exit(2) };
    let source = SocketExtManual::create_source(&socket, glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR, None::<&gio::Cancellable>, None, glib::Priority::DEFAULT, move |_, _| {
        let Ok(Some((data, _fds))) = proto::recv(&reader) else {
            quit.quit();
            return glib::ControlFlow::Break;
        };
        start_ok.set(true);
        let Some(msg) = ToHelper::decode(&data) else { return glib::ControlFlow::Continue };
        let ToHelper::Command(line) = &msg else {
            link::acknowledge(&view, &msg);
            return glib::ControlFlow::Continue;
        };
        let Some(cmd) = input::parse(line) else { return glib::ControlFlow::Continue };
        match cmd {
            Cmd::Ticket(t) => {
                sso.set(true);
                *ticket_cell.borrow_mut() = Some(t);
            }
            Cmd::Size(w, h, scale) => {
                toplevel.scale_changed(scale);
                toplevel.resized(w.max(1), h.max(1));
                view.resized(w.max(1), h.max(1));
            }
            Cmd::Go(u) => web.load_uri(&u),
            Cmd::Back => web.go_back(),
            Cmd::Forward => web.go_forward(),
            Cmd::Reload => web.reload(),
            Cmd::Focus(true) => view.focus_in(),
            Cmd::Focus(false) => view.focus_out(),
            Cmd::Visible(on) => {
                // A page that is not shown stops drawing (and animating) once its view is unmapped.
                view.set_visible(on);
                if on {
                    view.map();
                } else {
                    view.unmap();
                }
            }
            Cmd::Quit => {
                quit.quit();
                return glib::ControlFlow::Break;
            }
            ref c => input::deliver(&view, c),
        }
        glib::ControlFlow::Continue
    });
    source.attach(None);
    main_loop.run();
    // WebKit's own teardown is slow and has nothing left to save.
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_sign_in_chain_gets_the_launchers_user_agent() {
        assert!(sign_in_url("https://eu.shop.battle.net/api/auth/login?optLogin=true&ref=%2Fen-us"));
        assert!(sign_in_url("https://eu.shop.battle.net/api/auth/callback/battle-net?code=1"));
        assert!(sign_in_url("https://oauth.battle.net/authorize?response_type=code"));
        assert!(sign_in_url("https://eu.account.battle.net/login/en-us/?ref=x"));
        assert!(!sign_in_url("https://eu.shop.battle.net/en-us"));
        assert!(!sign_in_url("https://news.blizzard.com/en-gb"));
        assert!(!sign_in_url("https://evil-account.battle.net.example/login/"));
    }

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
}
