//! The launcher's web view: a helper process draws the page and hands over its pictures, and this module talks to it
//! (see `bnet-client-web` and `bnet-client-webproto`). On Wayland the pictures go to a subsurface (see `wlweb`); on
//! X11 they are copied into an image the window draws (see `pixweb`). Mouse and keyboard go back as one-line commands.
use crate::pixweb::PixelPresenter;
use crate::wlweb::{Place, Presenter};
use bnet_client_webproto::{self as proto, BufferInfo, DMABUF_ENV, DmabufSupport, SHM_MODE, SOCKET_ENV, ToHelper, ToLauncher};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

pub(crate) enum WebEvent {
    /// The page used up its login ticket and will want another.
    TicketNeeded,
    Url(String),
    Loading(bool),
    Nav { back: bool, forward: bool },
    /// The mouse pointer the page wants, by its CSS name.
    Cursor(String),
    /// Something for the log.
    Log(String),
    /// Something this version does not know.
    Ignored,
    Exited,
}

/// What a text message from the helper means.
fn event_of(kind: &str, text: String) -> WebEvent {
    match kind {
        "url" => WebEvent::Url(text),
        "ticket" => WebEvent::TicketNeeded,
        "loading" => WebEvent::Loading(text == "1"),
        "nav" => WebEvent::Nav { back: text.starts_with('1'), forward: text.ends_with('1') },
        "cursor" => WebEvent::Cursor(text),
        "log" => WebEvent::Log(text),
        // A kind this version does not know is skipped, not an error.
        _ => WebEvent::Ignored,
    }
}

/// Where the page's pictures go.
#[derive(Clone)]
pub(crate) enum Screen {
    /// A subsurface of the window, fed dmabufs straight from the graphics card.
    Wayland(Arc<Presenter>),
    /// Images the window draws itself.
    Pixels(Arc<PixelPresenter>),
}

impl Screen {
    fn set_socket(&self, sock: Arc<OwnedFd>) {
        match self {
            Self::Wayland(p) => p.set_socket(sock),
            Self::Pixels(p) => p.set_socket(sock),
        }
    }

    fn add_buffer(&self, info: BufferInfo, fds: Vec<OwnedFd>) {
        match self {
            Self::Wayland(p) => p.add_buffer(info, fds),
            Self::Pixels(p) => p.add_buffer(info, fds),
        }
    }

    fn present(&self, id: u32) {
        match self {
            Self::Wayland(p) => p.present(id),
            Self::Pixels(p) => p.present(id),
        }
    }

    fn forget(&self, id: u32) {
        match self {
            Self::Wayland(p) => p.forget(id),
            Self::Pixels(p) => p.forget(id),
        }
    }

    /// The window the page sits on is a new one (Wayland only).
    pub(crate) fn set_parent(&self, surface: usize) {
        if let Self::Wayland(p) = self {
            p.set_parent(surface);
        }
    }

    /// Where the page goes and whether it shows. True when the window should repaint to make it take effect.
    pub(crate) fn set(&self, place: Place, visible: bool) -> bool {
        match self {
            Self::Wayland(p) => p.set(place, visible),
            // The image is part of the window's own drawing.
            Self::Pixels(_) => false,
        }
    }
}

pub(crate) struct WebProc {
    child: Child,
    sock: Arc<OwnedFd>,
    pub(crate) presenter: Screen,
}

impl WebProc {
    /// Starts the helper on `url`. `ticket` is the account login that Battle.net's sign-in may be given; `presenter`
    /// shows the pictures the helper sends, drawn on the card `support` names (or in memory without it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(helper: &Path, url: &str, ticket: Option<&str>, profile: &Path, presenter: Screen, support: Option<&DmabufSupport>, log: Stdio, on_event: impl Fn(WebEvent) + Send + 'static) -> std::io::Result<WebProc> {
        let (mine, theirs) = proto::pair()?;
        let mut cmd = Command::new(helper);
        cmd.arg(url).env("BNET_CLIENT_LOGIN_DATA", profile).env(SOCKET_ENV, theirs.as_raw_fd().to_string()).env(DMABUF_ENV, support.map_or_else(|| SHM_MODE.to_string(), DmabufSupport::to_env));
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
        if let Some(t) = ticket {
            cmd.env("BNET_CLIENT_WEB_ST", t);
        }
        let child = cmd.spawn()?;
        drop(theirs);
        let sock = Arc::new(mine);
        presenter.set_socket(sock.clone());
        let (reader, shown) = (sock.clone(), presenter.clone());
        std::thread::spawn(move || {
            loop {
                let Ok(Some((data, fds))) = proto::recv(reader.as_fd()) else { break };
                match ToLauncher::decode(&data) {
                    Some(ToLauncher::Buffer(info)) => shown.add_buffer(info, fds),
                    Some(ToLauncher::Present(id)) => shown.present(id),
                    Some(ToLauncher::Forget(id)) => shown.forget(id),
                    Some(ToLauncher::Event { kind, text }) => on_event(event_of(&kind, text)),
                    None => {}
                }
            }
            on_event(WebEvent::Exited);
        });
        Ok(WebProc { child, sock, presenter })
    }

    pub(crate) fn command(&self, line: String) {
        let _ = proto::send(self.sock.as_fd(), &ToHelper::Command(line).encode(), &[]);
    }
}

impl Drop for WebProc {
    fn drop(&mut self) {
        self.command("quit".into());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The X key symbol for what Slint reports as the text of a key: letters and symbols are their own code point,
/// editing and arrow keys are Slint's private codes.
pub(crate) fn keyval(text: &str) -> Option<u32> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c {
        '\u{8}' => 0xff08,
        '\t' => 0xff09,
        '\n' | '\r' => 0xff0d,
        '\u{1b}' => 0xff1b,
        '\u{7f}' => 0xffff,
        '\u{f700}' => 0xff52,
        '\u{f701}' => 0xff54,
        '\u{f702}' => 0xff51,
        '\u{f703}' => 0xff53,
        '\u{f729}' => 0xff50,
        '\u{f72b}' => 0xff57,
        '\u{f72c}' => 0xff55,
        '\u{f72d}' => 0xff56,
        c if (c as u32) < 0x20 => return None,
        c if (c as u32) < 0x100 => c as u32,
        c if !(0xf700..=0xf8ff).contains(&(c as u32)) => 0x0100_0000 + c as u32,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_messages_become_events() {
        assert!(matches!(event_of("url", "https://a".into()), WebEvent::Url(u) if u == "https://a"));
        assert!(matches!(event_of("nav", "1 0".into()), WebEvent::Nav { back: true, forward: false }));
        assert!(matches!(event_of("nav", "0 1".into()), WebEvent::Nav { back: false, forward: true }));
        assert!(matches!(event_of("loading", "1".into()), WebEvent::Loading(true)));
        assert!(matches!(event_of("cursor", "pointer".into()), WebEvent::Cursor(c) if c == "pointer"));
        assert!(matches!(event_of("title", "x".into()), WebEvent::Ignored));
    }

    #[test]
    fn keys_become_x_key_symbols() {
        assert_eq!((keyval("a"), keyval("A"), keyval("\u{8}"), keyval("\n"), keyval("\u{f702}")), (Some(0x61), Some(0x41), Some(0xff08), Some(0xff0d), Some(0xff51)));
        assert_eq!(keyval("é"), Some(0xe9));
        assert_eq!(keyval("€"), Some(0x0100_20ac));
        assert_eq!((keyval("\u{f710}"), keyval(""), keyval("ab"), keyval("\u{1}")), (None, None, None, None));
    }
}
