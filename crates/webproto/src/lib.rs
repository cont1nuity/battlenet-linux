//! The wire between the launcher and its web page helper (`bnet-client-web`).
//!
//! One `SOCK_SEQPACKET` socket pair carries everything, one message per packet. The helper draws the page on the
//! graphics card and hands over its buffers as dmabufs (file descriptors travel with the packet); the launcher puts
//! them on a Wayland subsurface of its own window. Mouse and keyboard go the other way as one-line commands.
use rustix::net::{AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg, sendmsg, socketpair};
use std::io::{self, IoSlice, IoSliceMut};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

/// The version of the official Battle.net app whose requests the launcher's pages and sign-ins copy.
/// `packaging/check-official-client.sh` (run daily by the `Official client` workflow) compares it with the app's current version.
pub const OFFICIAL_CLIENT_VERSION: &str = "2.54.2.18141";

/// The Chrome the official app's browser is built on, as its own pages report it.
pub const OFFICIAL_CHROME_VERSION: &str = "108.0.5359.125";

/// What the official app's browser calls itself. Spelled out in full so that it is easy to find and compare; a test keeps
/// it in step with the two versions above.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Battle.net/2.54.2.18141 (retail) Chrome/108.0.5359.125 Safari/537.36";

/// What the official app calls itself when it fetches something without its browser.
pub const APP_USER_AGENT: &str = "Battle.net/2.54.2.18141 (retail)";

/// The version of the official downloader (the Agent), checked daily like the app's.
pub const OFFICIAL_AGENT_VERSION: &str = "2.42.2.9922";

/// What the official downloader calls itself to the version service and the CDN.
pub const AGENT_USER_AGENT: &str = "agent/2.42.2.9922";

/// What the official app's login window adds to the pages it opens, besides the `Device-Id`.
pub const LOGIN_HEADERS: [(&str, &str); 3] = [("x-bnet-sso", "false"), ("create-account-rel-attribute", "internal"), ("external-login-supported", "true")];

/// The headers with which the official app asks the login service to sign a page in with the session ticket.
pub const SSO_HEADERS: [(&str, &str); 2] = [("x-bnet-sso", "true"), ("x-bnet-sso-redirect", "true")];

/// Where a buffer's `modifier` says it is not a dmabuf but plain memory: one plane, 32 bits per pixel (`AR24`/`XR24`
/// blue first, `AB24`/`XB24` red first), in a memory file the launcher maps. Used where the launcher cannot show dmabufs (an X11 session).
pub const SHM_MODIFIER: u64 = u64::MAX;

/// What `BNET_CLIENT_WEB_DMABUF` holds when the launcher cannot show dmabufs and pages go over as plain memory.
pub const SHM_MODE: &str = "shm";

/// The most planes a buffer can have.
pub const MAX_PLANES: usize = 4;

/// Longest packet either side sends (a page address is the longest thing in one).
const MAX_PACKET: usize = 1 << 16;

/// The environment variable that tells the helper which socket end is its own.
pub const SOCKET_ENV: &str = "BNET_CLIENT_WEB_SOCKET";
/// The environment variable that tells the helper what the compositor takes: see [`DmabufSupport`].
pub const DMABUF_ENV: &str = "BNET_CLIENT_WEB_DMABUF";

/// What the launcher's compositor can show: the graphics card it renders on and the buffer formats it takes from it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DmabufSupport {
    /// The render node of the card the compositor prefers (`/dev/dri/renderD128`).
    pub node: String,
    /// DRM fourcc and modifier pairs.
    pub formats: Vec<(u32, u64)>,
}

impl DmabufSupport {
    /// `node;fourcc:modifier,fourcc:modifier,...` with the numbers in hex.
    pub fn to_env(&self) -> String {
        let formats: Vec<String> = self.formats.iter().map(|(f, m)| format!("{f:x}:{m:x}")).collect();
        format!("{};{}", self.node, formats.join(","))
    }

    pub fn from_env(text: &str) -> Option<Self> {
        let (node, formats) = text.split_once(';')?;
        let formats = formats
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|p| {
                let (f, m) = p.split_once(':')?;
                Some((u32::from_str_radix(f, 16).ok()?, u64::from_str_radix(m, 16).ok()?))
            })
            .collect::<Option<Vec<_>>>()?;
        (!node.is_empty()).then(|| Self { node: node.to_string(), formats })
    }
}

/// One plane of a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plane {
    pub offset: u32,
    pub stride: u32,
}

/// A buffer the helper draws pages into. The launcher keeps it under `id` until told to forget it.
#[derive(Debug, PartialEq, Eq)]
pub struct BufferInfo {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<Plane>,
}

/// From the helper to the launcher.
#[derive(Debug, PartialEq, Eq)]
pub enum ToLauncher {
    /// A buffer the launcher has not seen. The descriptors, one per plane, come with it.
    Buffer(BufferInfo),
    /// Show this buffer now.
    Present(u32),
    /// The helper has dropped this buffer; the launcher may too.
    Forget(u32),
    /// Something the launcher shows or reacts to: `url`, `title`, `loading`, `nav`, `ticket`, `cursor`.
    Event { kind: String, text: String },
}

/// From the launcher to the helper.
#[derive(Debug, PartialEq, Eq)]
pub enum ToHelper {
    /// The buffer has been on screen: the page may draw the next picture.
    Presented(u32),
    /// The compositor and the launcher are done with the buffer: the page may draw into it again.
    Released(u32),
    /// A line such as `size 800 500 1.5`, `move 10 20 0` or `go https://...`.
    Command(String),
}

fn put(out: &mut Vec<u8>, v: &[u8]) {
    out.extend_from_slice(v);
}

fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = b.split_at_checked(N)?;
    *b = rest;
    head.try_into().ok()
}

fn take_u32(b: &mut &[u8]) -> Option<u32> {
    take::<4>(b).map(u32::from_le_bytes)
}

fn take_text(b: &mut &[u8]) -> Option<String> {
    let len = take_u32(b)? as usize;
    let (head, rest) = b.split_at_checked(len)?;
    *b = rest;
    String::from_utf8(head.to_vec()).ok()
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    put(out, &(s.len() as u32).to_le_bytes());
    put(out, s.as_bytes());
}

impl ToLauncher {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        match self {
            Self::Buffer(b) => {
                o.push(b'B');
                for v in [b.id, b.width, b.height, b.fourcc, b.planes.len() as u32] {
                    put(&mut o, &v.to_le_bytes());
                }
                put(&mut o, &b.modifier.to_le_bytes());
                for p in &b.planes {
                    put(&mut o, &p.offset.to_le_bytes());
                    put(&mut o, &p.stride.to_le_bytes());
                }
            }
            Self::Present(id) => {
                o.push(b'P');
                put(&mut o, &id.to_le_bytes());
            }
            Self::Forget(id) => {
                o.push(b'F');
                put(&mut o, &id.to_le_bytes());
            }
            Self::Event { kind, text } => {
                o.push(b'E');
                put_text(&mut o, kind);
                put_text(&mut o, text);
            }
        }
        o
    }

    pub fn decode(mut b: &[u8]) -> Option<Self> {
        let b = &mut b;
        let (tag, rest) = b.split_first()?;
        *b = rest;
        Some(match tag {
            b'B' => {
                let (id, width, height, fourcc, n) = (take_u32(b)?, take_u32(b)?, take_u32(b)?, take_u32(b)?, take_u32(b)? as usize);
                let modifier = u64::from_le_bytes(take::<8>(b)?);
                if n == 0 || n > MAX_PLANES {
                    return None;
                }
                let planes = (0..n).map(|_| Some(Plane { offset: take_u32(b)?, stride: take_u32(b)? })).collect::<Option<Vec<_>>>()?;
                Self::Buffer(BufferInfo { id, width, height, fourcc, modifier, planes })
            }
            b'P' => Self::Present(take_u32(b)?),
            b'F' => Self::Forget(take_u32(b)?),
            b'E' => Self::Event { kind: take_text(b)?, text: take_text(b)? },
            _ => return None,
        })
    }
}

impl ToHelper {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        match self {
            Self::Presented(id) => {
                o.push(b'P');
                put(&mut o, &id.to_le_bytes());
            }
            Self::Released(id) => {
                o.push(b'R');
                put(&mut o, &id.to_le_bytes());
            }
            Self::Command(line) => {
                o.push(b'C');
                put(&mut o, line.as_bytes());
            }
        }
        o
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let (tag, mut rest) = b.split_first()?;
        Some(match tag {
            b'P' => Self::Presented(take_u32(&mut rest)?),
            b'R' => Self::Released(take_u32(&mut rest)?),
            b'C' => Self::Command(String::from_utf8(rest.to_vec()).ok()?),
            _ => return None,
        })
    }
}

/// A connected pair: the launcher keeps the first, the helper gets the second. The helper's end is inherited by a
/// child process; the launcher's is not.
pub fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let (a, b) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
    rustix::io::fcntl_setfd(&b, rustix::io::FdFlags::empty())?;
    Ok((a, b))
}

/// Sends one packet with `fds` along.
pub fn send(sock: impl AsFd, data: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    if data.len() > MAX_PACKET {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "packet too long"));
    }
    let mut space = [const { std::mem::MaybeUninit::<u8>::uninit() }; rustix::cmsg_space!(ScmRights(MAX_PLANES))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many descriptors"));
    }
    let sent = sendmsg(sock, &[IoSlice::new(data)], &mut control, SendFlags::NOSIGNAL)?;
    if sent != data.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "short packet"));
    }
    Ok(())
}

/// Waits for one packet. `None` once the other end is gone.
pub fn recv(sock: impl AsFd) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    let mut buf = vec![0u8; MAX_PACKET];
    let mut space = [const { std::mem::MaybeUninit::<u8>::uninit() }; rustix::cmsg_space!(ScmRights(MAX_PLANES))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let r = recvmsg(sock, &mut [IoSliceMut::new(&mut buf)], &mut control, RecvFlags::CMSG_CLOEXEC)?;
    let mut fds = Vec::new();
    for m in control.drain() {
        if let RecvAncillaryMessage::ScmRights(it) = m {
            fds.extend(it);
        }
    }
    if r.bytes == 0 && fds.is_empty() {
        return Ok(None);
    }
    if r.flags.contains(rustix::net::ReturnFlags::TRUNC) || r.flags.contains(rustix::net::ReturnFlags::CTRUNC) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "packet cut short"));
    }
    buf.truncate(r.bytes);
    Ok(Some((buf, fds)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_user_agent_carries_the_official_versions() {
        assert_eq!(super::APP_USER_AGENT, format!("Battle.net/{} (retail)", super::OFFICIAL_CLIENT_VERSION));
        assert_eq!(super::AGENT_USER_AGENT, format!("agent/{}", super::OFFICIAL_AGENT_VERSION));
        assert_eq!(super::USER_AGENT, format!("Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Battle.net/{} (retail) Chrome/{} Safari/537.36", super::OFFICIAL_CLIENT_VERSION, super::OFFICIAL_CHROME_VERSION));
    }

    use super::*;
    use std::io::{Read, Seek, Write};

    #[test]
    fn messages_survive_the_wire() {
        let b = ToLauncher::Buffer(BufferInfo { id: 7, width: 1000, height: 700, fourcc: 0x3432_5258, modifier: 0x0300_0000_0000_0001, planes: vec![Plane { offset: 0, stride: 4000 }, Plane { offset: 9, stride: 16 }] });
        for m in [b, ToLauncher::Present(3), ToLauncher::Forget(9), ToLauncher::Event { kind: "url".into(), text: "https://eu.shop.battle.net/é".into() }] {
            assert_eq!(ToLauncher::decode(&m.encode()).as_ref(), Some(&m));
        }
        for m in [ToHelper::Presented(1), ToHelper::Released(2), ToHelper::Command("move 1.5 2 0".into())] {
            assert_eq!(ToHelper::decode(&m.encode()).as_ref(), Some(&m));
        }
    }

    #[test]
    fn broken_packets_are_refused() {
        assert!(ToLauncher::decode(b"").is_none());
        assert!(ToLauncher::decode(b"Z1234").is_none());
        assert!(ToLauncher::decode(b"P12").is_none());
        // Zero planes, or more than a buffer can have.
        let mut none = ToLauncher::Buffer(BufferInfo { id: 1, width: 1, height: 1, fourcc: 0, modifier: 0, planes: vec![Plane { offset: 0, stride: 4 }] }).encode();
        none[17] = 0;
        assert!(ToLauncher::decode(&none).is_none());
        none[17] = 5;
        assert!(ToLauncher::decode(&none).is_none());
        // A text that claims more bytes than the packet has.
        assert!(ToLauncher::decode(&[b'E', 200, 0, 0, 0, b'a']).is_none());
        assert!(ToHelper::decode(b"R").is_none());
    }

    #[test]
    fn descriptors_travel_with_their_packet() {
        let (a, b) = pair().unwrap();
        let mut file = tempfile_in_memory();
        file.write_all(b"pixels").unwrap();
        send(&a, b"hello", &[file.as_fd()]).unwrap();
        send(&a, b"again", &[]).unwrap();
        let (data, fds) = recv(&b).unwrap().unwrap();
        assert_eq!((data.as_slice(), fds.len()), (&b"hello"[..], 1));
        let mut got = std::fs::File::from(fds.into_iter().next().unwrap());
        got.rewind().unwrap();
        let mut text = String::new();
        got.read_to_string(&mut text).unwrap();
        assert_eq!(text, "pixels");
        let (data, fds) = recv(&b).unwrap().unwrap();
        assert_eq!((data.as_slice(), fds.len()), (&b"again"[..], 0));
        drop(a);
        assert!(recv(&b).unwrap().is_none(), "a closed socket ends the stream");
    }

    fn tempfile_in_memory() -> std::fs::File {
        let fd = rustix::fs::memfd_create("test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        std::fs::File::from(fd)
    }

    #[test]
    fn dmabuf_support_round_trips_through_the_environment() {
        let s = DmabufSupport { node: "/dev/dri/renderD128".into(), formats: vec![(0x3432_5258, 0), (0x3432_5241, 0x0300_0000_0000_0001)] };
        assert_eq!(DmabufSupport::from_env(&s.to_env()), Some(s));
        assert_eq!(DmabufSupport::from_env("/dev/dri/renderD128;"), Some(DmabufSupport { node: "/dev/dri/renderD128".into(), formats: vec![] }));
        assert_eq!(DmabufSupport::from_env(";1:2"), None);
        assert_eq!(DmabufSupport::from_env("x;zz:1"), None);
    }
}
