//! The launcher's web view: a helper process draws the page off screen and streams pictures, and this module
//! talks to it (see `bnet-client-web`). Mouse and keyboard go back as one-line commands.
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Sender, channel};

/// The newest picture, waiting to be shown; a newer one replaces it, so a slow window never falls behind.
pub(crate) type FrameSlot = std::sync::Arc<std::sync::Mutex<Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>>>;

pub(crate) enum WebEvent {
    /// The page used up its login ticket and will want another.
    TicketNeeded,
    /// The helper's own window, to be moved into the launcher's.
    Xid(u32),
    /// A picture is in the slot.
    FrameReady,
    Url(String),
    Loading(bool),
    Nav { back: bool, forward: bool },
    /// Something this version does not know.
    Ignored,
    Exited,
}

/// One message from the helper: a header line, then the payload it announces. `None` at the end of the stream.
pub(crate) fn read_message(r: &mut impl BufRead, slot: &FrameSlot) -> std::io::Result<Option<WebEvent>> {
    // Pictures are a few megabytes at most; anything bigger is a broken stream.
    const MAX: usize = 64 << 20;
    let mut header = String::new();
    if r.read_line(&mut header)? == 0 {
        return Ok(None);
    }
    let parts: Vec<&str> = header.split_whitespace().collect();
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad message from the web helper");
    let len: usize = parts.last().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    if len > MAX {
        return Err(bad());
    }
    if let ["F", fw, fh, _] = parts.as_slice() {
        let (fw, fh): (u32, u32) = (fw.parse().map_err(|_| bad())?, fh.parse().map_err(|_| bad())?);
        if fw as usize * fh as usize * 4 != len {
            return Err(bad());
        }
        // The helper sends what cairo draws (blue first); the picture is read straight into its final buffer.
        let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(fw, fh);
        let bytes = buf.make_mut_bytes();
        r.read_exact(bytes)?;
        for px in bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        let was_empty = slot.lock().map_or(true, |mut s| s.replace(buf).is_none());
        return Ok(Some(if was_empty { WebEvent::FrameReady } else { WebEvent::Ignored }));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Some(match parts.as_slice() {
        ["T", kind, _] => {
            let text = String::from_utf8_lossy(&payload).into_owned();
            match *kind {
                "url" => WebEvent::Url(text),
                "ticket" => WebEvent::TicketNeeded,
                "xid" => text.parse().map_or(WebEvent::Ignored, WebEvent::Xid),
                "loading" => WebEvent::Loading(text == "1"),
                "nav" => WebEvent::Nav { back: text.starts_with('1'), forward: text.ends_with('1') },
                // A kind this version does not know is skipped, not an error.
                _ => WebEvent::Ignored,
            }
        }
        _ => return Err(bad()),
    }))
}

pub(crate) struct WebProc {
    child: Child,
    tx: Sender<String>,
}

impl WebProc {
    /// Starts the helper on `url`. `ticket` is the account login that Battle.net's sign-in may be given.
    pub(crate) fn spawn(helper: &Path, url: &str, ticket: Option<&str>, profile: &Path, embed: bool, slot: FrameSlot, on_event: impl Fn(WebEvent) + Send + 'static) -> std::io::Result<WebProc> {
        let mut cmd = Command::new(helper);
        if embed {
            // The page window goes into the launcher's X11 window, so it must be one too.
            cmd.env("BNET_CLIENT_WEB_EMBED", "1").env("GDK_BACKEND", "x11");
        }
        cmd.arg(url).env("BNET_CLIENT_LOGIN_DATA", profile).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        if let Some(t) = ticket {
            cmd.env("BNET_CLIENT_WEB_ST", t);
        }
        let mut child = cmd.spawn()?;
        let (mut stdin, stdout) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::with_capacity(1 << 16, stdout);
            while let Ok(Some(e)) = read_message(&mut r, &slot) {
                on_event(e);
            }
            on_event(WebEvent::Exited);
        });
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            for line in rx {
                if writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        Ok(WebProc { child, tx })
    }

    pub(crate) fn command(&self, line: String) {
        let _ = self.tx.send(line);
    }
}

impl Drop for WebProc {
    fn drop(&mut self) {
        let _ = self.tx.send("quit".into());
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
    use std::io::Cursor;

    #[test]
    fn frames_and_text_messages_are_read_in_order() {
        let mut data = Vec::new();
        data.extend(b"T url 5\nHello");
        data.extend(b"F 2 1 8\n");
        data.extend([3, 2, 1, 255, 6, 5, 4, 255]);
        data.extend(b"T nav 3\n1 0");
        let mut r = Cursor::new(data);
        let slot = FrameSlot::default();
        assert!(matches!(read_message(&mut r, &slot).unwrap(), Some(WebEvent::Url(t)) if t == "Hello"));
        assert!(matches!(read_message(&mut r, &slot).unwrap(), Some(WebEvent::FrameReady)));
        let picture = slot.lock().unwrap().take().unwrap();
        assert_eq!((picture.width(), picture.height(), picture.as_bytes()), (2, 1, &[1u8, 2, 3, 255, 4, 5, 6, 255][..]), "blue-first becomes red-first");
        assert!(matches!(read_message(&mut r, &slot).unwrap(), Some(WebEvent::Nav { back: true, forward: false })));
        assert!(read_message(&mut r, &slot).unwrap().is_none());
    }

    #[test]
    fn a_newer_picture_replaces_one_nobody_has_taken_yet() {
        let mut data = Vec::new();
        for v in [10u8, 20] {
            data.extend(b"F 1 1 4\n");
            data.extend([v, v, v, 255]);
        }
        let (mut r, slot) = (Cursor::new(data), FrameSlot::default());
        assert!(matches!(read_message(&mut r, &slot).unwrap(), Some(WebEvent::FrameReady)));
        assert!(matches!(read_message(&mut r, &slot).unwrap(), Some(WebEvent::Ignored)), "the window is told once");
        assert_eq!(slot.lock().unwrap().as_ref().unwrap().as_bytes()[0], 20);
    }

    #[test]
    fn a_picture_that_does_not_match_its_size_is_refused() {
        assert!(read_message(&mut Cursor::new(b"F 2 2 4\n1234".to_vec()), &FrameSlot::default()).is_err());
        assert!(read_message(&mut Cursor::new(b"F 1 1 999999999999\n".to_vec()), &FrameSlot::default()).is_err());
        assert!(read_message(&mut Cursor::new(b"hello\n".to_vec()), &FrameSlot::default()).is_err());
    }

    #[test]
    fn keys_become_x_key_symbols() {
        assert_eq!((keyval("a"), keyval("A"), keyval("\u{8}"), keyval("\n"), keyval("\u{f702}")), (Some(0x61), Some(0x41), Some(0xff08), Some(0xff0d), Some(0xff51)));
        assert_eq!(keyval("é"), Some(0xe9));
        assert_eq!(keyval("€"), Some(0x0100_20ac));
        assert_eq!((keyval("\u{f710}"), keyval(""), keyval("ab"), keyval("\u{1}")), (None, None, None, None));
    }
}
