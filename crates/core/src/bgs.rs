//! Game-service logon, as the WoW client does it, to learn the BattleTag and every WoW license of an account.
//!
//! Wire format and message layout follow Waypoint's public implementation (BSD-0,
//! github.com/wowlocal/waypoint-launcher, `WoWAccountDiscovery` / `WoWAccountWire`): a frame is a two-byte
//! big-endian header length, a protobuf header and a body of the size the header gives. Every size read
//! from the server is bounded before anything is allocated or awaited.
use anyhow::{Context, Result, anyhow, bail};
use crate::wire::{Header, MAX_HEADER, Msg, Writer, frame};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAMES: usize = 100;
const MAX_BYTES: usize = 4 * 1_048_576;
const MAX_LINKS: usize = 100;
const MAX_LICENSES: usize = 40;

pub(crate) const SVC_AUTHENTICATION: u32 = 0xc02f_8216;
pub(crate) const SVC_AUTH_LISTENER: u32 = 0x9da8_116b;
pub(crate) const SVC_AUTH_LISTENER_NAME: u32 = 0xecb8_b826;
const SVC_ACCOUNT: u32 = 0x22dc_2464;

/// The service asked for a security check instead of signing in; the token is too old to be used as it is.
#[derive(Debug)]
pub struct SecurityCheck;

impl std::fmt::Display for SecurityCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the service wants a security check for this login")
    }
}

impl std::error::Error for SecurityCheck {}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct License {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub account_id: String,
    pub battletag: Option<String>,
    pub licenses: Vec<License>,
    /// The licenses on the test servers (PTR and betas), listed with the others.
    pub dev_licenses: Vec<License>,
}

pub struct Params<'a> {
    pub token: &'a str,
    pub build: u64,
    /// The game as a four-character code in a number ("WoW" is 5730135).
    pub program: u64,
    pub platform: &'a str,
    pub locale: &'a str,
    pub region_id: u64,
}

pub fn program_code(key: &str) -> u64 {
    key.bytes().fold(0u64, |a, b| a << 8 | u64::from(b))
}

/// Host and region number the service uses for a play region.
pub fn endpoint(region: &str) -> Result<(String, u64)> {
    let id = match region.to_lowercase().as_str() {
        "us" => 1,
        "eu" => 2,
        "kr" => 3,
        r => bail!("looking up accounts is not supported for region '{r}'"),
    };
    Ok((format!("{}.actual.battle.net", region.to_lowercase()), id))
}

/// The region number of the test servers, where the licenses for the PTR and the betas live.
pub const TEST_REGION: u64 = 98;


// ---------- session ----------

struct Session<'a, S> {
    s: &'a mut S,
    owner: u64,
    next_token: u64,
    frames: usize,
    bytes: usize,
    logged_on: bool,
    battletag: Option<String>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Session<'_, S> {
    async fn exact(&mut self, n: usize) -> Result<Vec<u8>> {
        self.bytes += n;
        if self.bytes > MAX_BYTES {
            bail!("too much data from the service");
        }
        let mut buf = vec![0u8; n];
        self.s.read_exact(&mut buf).await.context("connection to the service closed")?;
        Ok(buf)
    }

    async fn receive(&mut self) -> Result<(Header, Vec<u8>)> {
        self.frames += 1;
        if self.frames > MAX_FRAMES {
            bail!("too many frames from the service");
        }
        let len = {
            let p = self.exact(2).await?;
            let l = usize::from(p[0]) << 8 | usize::from(p[1]);
            if l == 0 || l > MAX_HEADER {
                bail!("bad header length {l}");
            }
            l
        };
        let h = Header::parse(&self.exact(len).await?)?;
        let body = self.exact(h.size).await?;
        Ok((h, body))
    }

    /// Sends a request and waits for its reply, taking the notifications that arrive meanwhile.
    async fn call(&mut self, hash: u32, method: u64, body: &[u8]) -> Result<Vec<u8>> {
        let token = self.next_token;
        self.next_token += 1;
        self.s.write_all(&frame(method, token, Some(hash), body)).await?;
        loop {
            let (h, reply) = self.receive().await?;
            if !h.is_response() {
                self.notification(&h, &reply)?;
                continue;
            }
            if h.token != token {
                bail!("reply out of order");
            }
            if h.status != 0 {
                bail!("the service refused request {method} (status {})", h.status);
            }
            return Ok(reply);
        }
    }

    fn notification(&mut self, h: &Header, body: &[u8]) -> Result<()> {
        match h.hash {
            Some(SVC_AUTH_LISTENER | SVC_AUTH_LISTENER_NAME) => {}
            _ => bail!("unexpected notification"),
        }
        match h.method & 0x3fff_ffff {
            1 => {
                let result = Msg::parse(body)?;
                let status = result.uint(1, Some(0))?;
                if status != 0 {
                    bail!("the service refused the login (status {status}); the saved login may have expired");
                }
                let record = result.message(2)?;
                if record.uint(1, None)? != self.owner {
                    bail!("the service signed in as a different account");
                }
                self.battletag = record.bytes(3).ok().filter(|b| b.len() <= 256).and_then(|b| std::str::from_utf8(b).ok()).and_then(valid_battletag);
                self.logged_on = true;
            }
            2 => {
                Msg::parse(body)?;
            }
            3 if body.is_empty() => {}
            // The service wants a web security check, which a lookup cannot answer.
            4 => return Err(SecurityCheck.into()),
            m => bail!("unexpected login notification {m}"),
        }
        Ok(())
    }
}

pub(crate) fn valid_battletag(t: &str) -> Option<String> {
    let t = t.trim();
    let (name, num) = t.split_once('#')?;
    let ok = !name.is_empty() && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) && !t.chars().any(char::is_control) && !name.contains('#');
    ok.then(|| t.to_string())
}

/// A reply as text for the log, nested messages included, with the account's own numbers blanked: which fields say a
/// license is banned, locked or how much game time is left is read off real replies.
fn describe(bytes: &[u8], hide: &[u64], depth: u32) -> String {
    use crate::wire::Value;
    let Ok(m) = Msg::parse(bytes) else { return format!("bytes[{}]", bytes.len()) };
    let mut keys: Vec<_> = m.f.keys().copied().collect();
    keys.sort_unstable();
    let mut out = Vec::new();
    for k in keys {
        for v in &m.f[&k] {
            out.push(match v {
                Value::Varint(x) | Value::Fixed64(x) if hide.contains(x) => format!("{k}=#"),
                Value::Varint(x) | Value::Fixed64(x) => format!("{k}={x}"),
                Value::Fixed32(x) => format!("{k}={x}"),
                Value::Bytes(b) => match std::str::from_utf8(b) {
                    Ok(t) if !t.is_empty() && t.len() <= 64 && !t.contains('#') && t.chars().all(|c| !c.is_control()) => format!("{k}=\"{t}\""),
                    _ if depth < 4 && !b.is_empty() && Msg::parse(b).is_ok() => format!("{k}={{{}}}", describe(b, hide, depth + 1)),
                    _ => format!("{k}=bytes[{}]", b.len()),
                },
            });
        }
    }
    out.join(" ")
}

fn valid_license_name(n: &str) -> bool {
    !n.is_empty() && n.chars().count() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric())
}

fn natural_key(name: &str) -> (String, u64) {
    let digits: String = name.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    (name[..name.len() - digits.len()].to_string(), digits.parse().unwrap_or(0))
}

/// Runs the whole conversation on an open stream: connect, logon, list accounts, resolve their names.
pub async fn session<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, p: &Params<'_>) -> Result<Lookup> {
    let owner: u64 = p.token.rsplit('-').next().and_then(|s| s.parse().ok()).filter(|&o| o > 0).context("the saved login has no account number")?;
    let mut ses = Session { s: stream, owner, next_token: 1, frames: 0, bytes: 0, logged_on: false, battletag: None };

    let mut connect = Writer::default();
    connect.varint(3, 1);
    ses.s.write_all(&frame(1, 0, None, &connect.0)).await?;
    let (h, _) = ses.receive().await?;
    if !h.is_response() || h.token != 0 {
        bail!("unexpected reply to connect");
    }
    if h.status != 0 {
        bail!("the service refused the connection (status {})", h.status);
    }

    let mut logon = Writer::default();
    logon.varint(1, p.program);
    logon.string(2, p.platform);
    logon.string(3, p.locale);
    logon.varint(4, p.build);
    logon.message(10, |w| w.string(1, p.token));
    ses.call(SVC_AUTHENTICATION, 1, &logon.0).await?;
    // The reply only acknowledges the request; who we are arrives as a notification.
    while !ses.logged_on {
        let (h, body) = ses.receive().await?;
        if h.is_response() {
            bail!("unexpected reply while logging in");
        }
        ses.notification(&h, &body)?;
    }

    let list = ses.call(SVC_ACCOUNT, 108, &[]).await?;
    crate::login::note_launcher(&format!("account list reply: {}", describe(&list, &[owner], 0)));
    let links = Msg::parse(&list)?.message(1)?.repeated_bytes(1)?.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>();
    if links.len() > MAX_LINKS {
        bail!("account list too long");
    }
    let mut seen = std::collections::HashSet::new();
    let mut handles = Vec::new();
    for raw in links {
        let m = Msg::parse(&raw)?;
        let (id, program, region) = (m.uint(1, None)?, m.uint(2, None)?, m.uint(3, None)?);
        if id == 0 || !seen.insert((id, program, region)) {
            bail!("malformed account list");
        }
        if program == p.program && (region == p.region_id || region == TEST_REGION) {
            handles.push((id, region, raw));
        }
    }
    if handles.len() > MAX_LICENSES {
        bail!("too many accounts");
    }
    let mut licenses = Vec::new();
    let mut dev_licenses = Vec::new();
    for (id, region, raw) in handles {
        let mut req = Writer::default();
        req.bytes(1, &raw);
        let reply = ses.call(SVC_ACCOUNT, 201, &req.0).await?;
        let info = Msg::parse(&reply)?.message(1)?;
        if info.uint(1, None)? != owner {
            bail!("the service returned an account of someone else");
        }
        crate::login::note_launcher(&format!("license reply: {}", describe(&reply, &[owner, id], 0)));
        let name = std::str::from_utf8(info.bytes(2)?).context("account name")?.to_string();
        if !valid_license_name(&name) {
            bail!("unusable account name from the service");
        }
        if region == TEST_REGION { dev_licenses.push(License { id, name }) } else { licenses.push(License { id, name }) }
    }
    for list in [&mut licenses, &mut dev_licenses] {
        list.sort_by(|a, b| natural_key(&a.name).cmp(&natural_key(&b.name)).then(a.id.cmp(&b.id)));
    }
    Ok(Lookup { account_id: owner.to_string(), battletag: ses.battletag, licenses, dev_licenses })
}

/// Opens the TLS connection to a region's game-service endpoint.
// The ring provider is marked deprecated only for lacking post-quantum key exchange, which this service does not use.
#[allow(deprecated)]
pub(crate) async fn connect_tls(region: &str) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    let (host, _) = endpoint(region)?;
    let tcp = tokio::net::TcpStream::connect((host.as_str(), 1119)).await.with_context(|| format!("connecting to {host}"))?;
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_root_certificates(rustls_roots()).with_no_client_auth();
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host)?;
    tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.context("TLS handshake")
}

/// One bounded attempt on a fresh TLS connection.
pub async fn lookup(region: &str, p: &Params<'_>) -> Result<Lookup> {
    tokio::time::timeout(Duration::from_secs(35), async {
        let mut tls = connect_tls(region).await?;
        session(&mut tls, p).await
    })
    .await
    .map_err(|_| anyhow!("the service took too long to answer"))?
}

fn rustls_roots() -> tokio_rustls::rustls::RootCertStore {
    tokio_rustls::rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::RESPONSE_SERVICE;
    use tokio::io::{DuplexStream, duplex};

    const WOW: u64 = 5_730_135;
    const OWNER: u64 = 424242;

    fn response(token: u64, status: u64, body: &[u8]) -> Vec<u8> {
        let mut h = Writer::default();
        h.varint(1, RESPONSE_SERVICE);
        h.varint(3, token);
        h.varint(5, body.len() as u64);
        if status != 0 {
            h.varint(6, status);
        }
        let mut out = vec![(h.0.len() >> 8) as u8, h.0.len() as u8];
        out.extend_from_slice(&h.0);
        out.extend_from_slice(body);
        out
    }

    fn notify(method: u64, body: &[u8]) -> Vec<u8> {
        frame(method, 0, Some(SVC_AUTH_LISTENER), body)
    }

    /// None once the client has hung up, so a client that bails early ends the fake server too.
    async fn read_request(s: &mut DuplexStream) -> Option<(Header, Vec<u8>)> {
        let mut l = [0u8; 2];
        s.read_exact(&mut l).await.ok()?;
        let mut hb = vec![0u8; usize::from(l[0]) << 8 | usize::from(l[1])];
        s.read_exact(&mut hb).await.ok()?;
        let h = Header::parse(&hb).unwrap();
        let mut body = vec![0u8; h.size];
        s.read_exact(&mut body).await.ok()?;
        Some((h, body))
    }

    fn link(id: u64, program: u64, region: u64) -> Vec<u8> {
        let mut w = Writer::default();
        w.varint(1, id);
        w.varint(2, program);
        w.varint(3, region);
        w.0
    }

    fn details(owner: u64, name: &str) -> Vec<u8> {
        let mut w = Writer::default();
        w.message(1, |i| {
            i.varint(1, owner);
            i.string(2, name);
        });
        w.0
    }

    /// Plays the service: logon outcome for `logon_owner` with `logon_status`, three EU WoW licenses (listed out of order), one US and one other game.
    async fn server(mut s: DuplexStream, logon_owner: u64, logon_status: u64, details_owner: u64) {
        let Some((h, _)) = read_request(&mut s).await else { return };
        assert_eq!((h.method, h.token, h.hash), (1, 0, None));
        s.write_all(&response(0, 0, &[])).await.unwrap();

        let Some((h, body)) = read_request(&mut s).await else { return };
        assert_eq!((h.method, h.hash), (1, Some(SVC_AUTHENTICATION)));
        let m = Msg::parse(&body).unwrap();
        assert_eq!(m.uint(1, None).unwrap(), WOW);
        assert_eq!(m.bytes(2).unwrap(), b"Wn64");
        assert_eq!(m.bytes(3).unwrap(), b"enUS");
        assert_eq!(m.uint(4, None).unwrap(), 71535);
        assert_eq!(m.message(10).unwrap().bytes(1).unwrap(), b"EU-0123456789abcdef0123456789abcdef-424242");
        s.write_all(&response(h.token, 0, &[])).await.unwrap();
        s.write_all(&notify(2, &[])).await.unwrap();
        let mut res = Writer::default();
        if logon_status != 0 {
            res.varint(1, logon_status);
        } else {
            res.message(2, |r| {
                r.varint(1, logon_owner);
                r.string(3, "Tester#1234");
            });
        }
        s.write_all(&notify(1, &res.0)).await.unwrap();
        if logon_status != 0 || logon_owner != OWNER {
            return;
        }

        let Some((h, _)) = read_request(&mut s).await else { return };
        assert_eq!((h.method, h.hash), (108, Some(SVC_ACCOUNT)));
        let mut list = Writer::default();
        list.message(1, |l| {
            for (id, prog, reg) in [(30, WOW, 2), (10, WOW, 2), (99, WOW, 1), (77, 1_213_670_227, 2), (20, WOW, 2), (40, WOW, TEST_REGION)] {
                l.bytes(1, &link(id, prog, reg));
            }
        });
        s.write_all(&response(h.token, 0, &list.0)).await.unwrap();

        for _ in 0..4 {
            let Some((h, body)) = read_request(&mut s).await else { return };
            assert_eq!((h.method, h.hash), (201, Some(SVC_ACCOUNT)));
            let id = Msg::parse(Msg::parse(&body).unwrap().bytes(1).unwrap()).unwrap().uint(1, None).unwrap();
            s.write_all(&response(h.token, 0, &details(details_owner, &format!("WoW{}", id / 10)))).await.unwrap();
        }
    }

    fn params() -> Params<'static> {
        Params { token: "EU-0123456789abcdef0123456789abcdef-424242", build: 71535, program: WOW, platform: "Wn64", locale: "enUS", region_id: 2 }
    }

    #[tokio::test]
    async fn lists_every_license_of_the_region_and_the_battletag() {
        let (mut client, srv) = duplex(1 << 16);
        let t = tokio::spawn(server(srv, OWNER, 0, OWNER));
        let r = session(&mut client, &params()).await.unwrap();
        t.await.unwrap();
        assert_eq!(r.battletag.as_deref(), Some("Tester#1234"));
        assert_eq!(r.account_id, "424242");
        // Sorted by name, only the EU WoW links.
        assert_eq!(r.licenses.iter().map(|l| (l.id, l.name.as_str())).collect::<Vec<_>>(), vec![(10, "WoW1"), (20, "WoW2"), (30, "WoW3")]);
        // The test servers' licenses come in the same list.
        assert_eq!(r.dev_licenses.iter().map(|l| (l.id, l.name.as_str())).collect::<Vec<_>>(), vec![(40, "WoW4")]);
    }

    #[tokio::test]
    async fn a_security_check_request_is_told_apart_from_a_failure() {
        let (mut client, mut srv) = duplex(1 << 16);
        tokio::spawn(async move {
            let _ = read_request(&mut srv).await;
            srv.write_all(&response(0, 0, &[])).await.unwrap();
            let _ = read_request(&mut srv).await;
            srv.write_all(&notify(4, &[])).await.unwrap();
            let _ = read_request(&mut srv).await;
        });
        let err = session(&mut client, &params()).await.unwrap_err();
        assert!(err.downcast_ref::<SecurityCheck>().is_some(), "{err:#}");
    }

    #[tokio::test]
    async fn refused_logon_is_an_error() {
        let (mut client, srv) = duplex(1 << 16);
        let t = tokio::spawn(server(srv, OWNER, 25, OWNER));
        let e = session(&mut client, &params()).await.unwrap_err().to_string();
        drop(client);
        t.await.unwrap();
        assert!(e.contains("expired"), "{e}");
    }

    #[tokio::test]
    async fn other_accounts_session_is_refused() {
        let (mut client, srv) = duplex(1 << 16);
        let t = tokio::spawn(server(srv, 999, 0, OWNER));
        let e = session(&mut client, &params()).await.unwrap_err().to_string();
        drop(client);
        t.await.unwrap();
        assert!(e.contains("different account"), "{e}");
        let (mut client, srv) = duplex(1 << 16);
        let t = tokio::spawn(server(srv, OWNER, 0, 999));
        let e = session(&mut client, &params()).await.unwrap_err().to_string();
        drop(client);
        t.await.unwrap();
        assert!(e.contains("someone else"), "{e}");
    }

    #[test]
    fn proto_roundtrip_and_limits() {
        let mut w = Writer::default();
        w.varint(1, 300);
        w.string(2, "hi");
        w.message(3, |m| m.varint(1, u64::MAX));
        let m = Msg::parse(&w.0).unwrap();
        assert_eq!(m.uint(1, None).unwrap(), 300);
        assert_eq!(m.bytes(2).unwrap(), b"hi");
        assert_eq!(m.message(3).unwrap().uint(1, None).unwrap(), u64::MAX);
        assert!(Msg::parse(&w.0[..w.0.len() - 1]).is_err());
        assert!(Msg::parse(&[0x00, 0x01]).is_err(), "field number 0");
        assert!(Msg::parse(&[0x0a, 0x7f, 0x01]).is_err(), "length beyond data");
    }

    #[test]
    fn frame_layout_matches_the_wire_format() {
        // header: service 0, method 1, token 2, size 3, then the fixed32 hash field.
        let f = frame(1, 2, Some(0xc02f_8216), &[7, 7, 7]);
        assert_eq!(&f[..2], &[0, 13]);
        assert_eq!(&f[2..10], &[0x08, 0x00, 0x10, 0x01, 0x18, 0x02, 0x28, 0x03]);
        assert_eq!(&f[10..15], &[0x5d, 0x16, 0x82, 0x2f, 0xc0]);
        assert_eq!(&f[15..], &[7, 7, 7]);
    }

    #[test]
    fn tags_programs_and_names() {
        assert_eq!(program_code("WoW"), WOW);
        assert_eq!(valid_battletag(" Name#1234 "), Some("Name#1234".into()));
        for bad in ["Name", "#1", "Name#", "Na#me#1", "Name#12a", "Na\nme#1"] {
            assert_eq!(valid_battletag(bad), None, "{bad}");
        }
        assert!(valid_license_name("WoW12") && !valid_license_name("WoW 1") && !valid_license_name(""));
        let mut v = vec!["WoW10", "WoW2", "WoW1"];
        v.sort_by_key(|n| natural_key(n));
        assert_eq!(v, ["WoW1", "WoW2", "WoW10"]);
        assert_eq!(endpoint("EU").unwrap(), ("eu.actual.battle.net".to_string(), 2));
        assert!(endpoint("cn").is_err());
    }
}
