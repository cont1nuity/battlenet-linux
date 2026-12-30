//! Friends, presence and whispers over the game service, as the Battle.net app uses them.
//!
//! Service layouts come from the public v2 client protocol descriptions (TrinityCore's `Client/api`). Calls name
//! their service by hash in the frame header and the server answers the same way, so no bind step is needed.
use crate::bgs::{self, SVC_AUTH_LISTENER, SVC_AUTH_LISTENER_NAME, SVC_AUTHENTICATION};
use crate::wire::{Header, MAX_BODY, MAX_HEADER, Msg, Writer, frame, frame_with, reply};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Calls about the connection itself.
const SVC_CONNECTION: u32 = 0x6544_6991;
/// The account service the app itself asks for the state of a game account (method 31).
const SVC_ACCOUNT: u32 = 0x62da_0891;
const SVC_FRIENDS: u32 = 0x5869_be8c;
const SVC_FRIENDS_LISTENER: [u32; 2] = [0xdbc0_1a89, 0xf36d_2a3c];
const SVC_PRESENCE: u32 = 0x138d_200c;
const SVC_PRESENCE_LISTENER: [u32; 2] = [0xf472_9709, 0x848f_5470];
const SVC_WHISPER: u32 = 0xfee1_aa14;
const SVC_SESSION: u32 = 0x7b37_d770;
const SVC_WHISPER_LISTENER: [u32; 2] = [0x6261_5e21, 0x2a6f_55f4];

const KEEPALIVE_EVERY: Duration = Duration::from_secs(30);
const MAX_PAGES: usize = 50;
const PRESENCE_CHUNK: usize = 200;
/// A refused chunk is asked for again in pieces this big, so one account the service dislikes costs few friends.
const PRESENCE_RETRY_CHUNK: usize = 20;
const MAX_TEXT: usize = 2000;

/// A login token; printing it shows nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Friend {
    pub id: u64,
    pub battletag: String,
    pub name: Option<String>,
    pub note: Option<String>,
    /// When the friendship began, in seconds since 1970, when the service says so.
    pub since: Option<u64>,
    /// In the Favorites group.
    pub favorite: bool,
    /// A Real ID friend (the full name is known), not only a BattleTag one.
    pub real_id: bool,
}

impl Friend {
    pub fn display(&self) -> &str {
        self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.battletag)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub id: u64,
    pub name: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Offline,
    Online,
    Away,
    Busy,
}

/// One presence field as the service reports it.
#[derive(Debug, Clone, PartialEq)]
struct Field {
    title: u32,
    group: u32,
    field: u32,
    /// Which game account of the account a field belongs to (group 2); 0 for the account itself.
    unique: u64,
    value: Value,
    deleted: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    None,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub peer: u64,
    pub from: u64,
    pub text: String,
    /// Server time of the message in microseconds; also its place in the conversation.
    pub time_us: u64,
    pub position: u64,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Signed in; the friends list follows.
    Online { account: u64, battletag: Option<String> },
    /// The service wants a web security check; a login window is open for it.
    Verifying,
    Friends(Vec<Friend>),
    FriendAdded(Friend),
    FriendRemoved(u64),
    Received(Vec<Invite>),
    Sent(Vec<Invite>),
    ReceivedAdded(Invite),
    ReceivedRemoved(u64),
    SentAdded(Invite),
    SentRemoved(u64),
    /// What a friend is doing now; sent whenever it changes.
    Presence { account: u64, status: Status, activity: Option<String>, avatar: Option<u32>, last_online: Option<u64>, game: Option<String> },
    Whisper(Chat),
    History { peer: u64, messages: Vec<Chat> },
    /// Conversations the service already knows: peer account and BattleTag.
    Conversations(Vec<(u64, String)>),
    /// Conversations with messages not read yet, each with the time up to which the account has read them.
    Unread(Vec<(u64, u64)>),
    /// When each conversation last had a message, in microseconds.
    LastMessages(Vec<(u64, u64)>),
    Typing { peer: u64, typing: bool },
    /// A request failed; the connection is still up.
    Failed(String),
    /// A line for the chat log about what the service sent (names and numbers of fields, never their contents).
    Diag(String),
    /// The connection is gone; it is retried unless the saved login was refused.
    Offline { reason: String, retrying: bool },
    /// The login to save for the next sign-in, handed out at every one. One made with `GameToken` does not last.
    SavedLogin(Secret),
    /// The login token the service made for a game, answering `Command::GameToken`.
    GameToken { title: u64, token: Result<Secret, String> },
    /// What the service says about a game account, answering `Command::AccountStatus`.
    AccountStatus { id: u64, status: Result<AccountStatus, String> },
    /// What the account has, answering `Command::Possessions`.
    Possessions(Result<Possessions, String>),
}

/// What tells which games an account has: its licenses, and the games it has a game account for (their program codes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Possessions {
    pub licenses: HashSet<u64>,
    pub programs: HashSet<u64>,
}

impl Possessions {
    /// Reads the `GetAccountState` answer. It holds the owner's name and mail address too, so it is never logged.
    fn parse(body: &[u8]) -> Result<Possessions> {
        let state = Msg::parse(body)?.opt_message(1)?.unwrap_or_default();
        let mut p = Possessions::default();
        // The account's own licenses, and those of each of its game accounts.
        let account = state.opt_message(1)?.map(|a| a.messages(3)).transpose()?.unwrap_or_default();
        let games = state.messages(5)?;
        for g in &games {
            p.programs.extend(g.opt_uint(9)?);
        }
        let of_games = games.iter().map(|g| g.messages(10)).collect::<Result<Vec<_>>>()?;
        for l in account.iter().chain(of_games.iter().flatten()) {
            p.licenses.insert(l.uint(1, None)?);
        }
        for region in state.messages(7)? {
            for handle in region.messages(4)? {
                p.programs.insert(handle.uint(2, None)?);
            }
        }
        // Every account has some license; an answer without any says nothing.
        if p.licenses.is_empty() {
            bail!("no licenses in the answer (fields {:?})", state.f.keys().collect::<BTreeSet<_>>());
        }
        Ok(p)
    }
}

/// Whether a game account may play, and how long its game time lasts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountStatus {
    pub banned: bool,
    pub suspended: bool,
    pub locked: bool,
    pub suspension_expires: Option<u64>,
    pub unlimited_time: bool,
    pub subscription: bool,
    pub recurring: bool,
    /// When the game time or subscription runs out, as the service counts it (seconds, milliseconds or microseconds).
    pub play_time_expires: Option<u64>,
    /// A starter or trial account.
    pub trial: bool,
    /// The licenses (products and expansions) this game account has.
    pub licenses: Vec<u64>,
}

impl AccountStatus {
    /// Reads the `GetGameAccountState` answer.
    fn parse(body: &[u8]) -> Result<AccountStatus> {
        let state = Msg::parse(body)?.opt_message(1)?.unwrap_or_default();
        let flag = |m: &Msg, n: u32| m.opt_uint(n).map(|v| v.unwrap_or(0) != 0);
        let mut s = AccountStatus::default();
        if let Some(l) = state.opt_message(1)? {
            s.trial = flag(&l, 4)?;
            // Each license is a message whose first field is its number.
            s.licenses = l.repeated_bytes(10)?.into_iter().filter_map(|b| Msg::parse(b).ok()?.uint(1, None).ok()).collect();
        }
        if let Some(g) = state.opt_message(3)? {
            s.suspended = flag(&g, 4)?;
            s.banned = flag(&g, 5)?;
            s.suspension_expires = g.opt_uint(6)?.filter(|t| *t > 0);
            s.locked = flag(&g, 8)?;
        }
        if let Some(t) = state.opt_message(2)? {
            s.unlimited_time = flag(&t, 3)?;
            s.play_time_expires = t.opt_uint(5)?.filter(|t| *t > 0);
            s.subscription = flag(&t, 6)?;
            s.recurring = flag(&t, 7)?;
        }
        Ok(s)
    }
}

#[derive(Debug, Clone)]
pub enum Command {
    Send { to: u64, text: String },
    History { peer: u64 },
    Typing { peer: u64, typing: bool },
    MarkRead { peer: u64 },
    /// Sets the account's own avatar, by its id in Blizzard's avatar list.
    SetAvatar { id: u32 },
    /// Puts a friend into the Favorites group or takes them out.
    SetFavorite { id: u64, on: bool },
    /// Sets the note kept on a friend; an empty one removes it.
    SetNote { id: u64, note: String },
    /// Asks a BattleTag friend to become a Real ID friend.
    RealId { id: u64 },
    AddFriend { battletag: String },
    Accept { id: u64, level: u32 },
    Decline { id: u64 },
    Revoke { id: u64 },
    Remove { account: u64 },
    SetStatus(Status),
    /// Ask for a login token for a game (its program code), as the app does before it starts one.
    GameToken { title: u64 },
    /// Ask whether a game account (id, program code, region number) is banned, locked or out of game time.
    AccountStatus { id: u64, program: u64, region: u64 },
    /// Ask which licenses and game accounts the account has.
    Possessions,
    Stop,
}

/// Answers the service's web security check: opens the address, returns the token the page ends with.
pub type Challenge = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;

/// What it takes to sign in; the token is the saved login and is never printed.
#[derive(Clone)]
pub struct Credentials {
    pub token: String,
    pub region: String,
    pub build: u64,
    pub program: u64,
    pub platform: String,
    pub locale: String,
    pub challenge: Option<Challenge>,
    /// The name the user logged in with, when it is known. Never printed.
    pub email: Option<String>,
    /// Where the newest saved token is read from at every (re)connect, so a reconnect never uses an old one.
    pub token_source: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("region", &self.region).field("program", &self.program).finish_non_exhaustive()
    }
}

/// A running connection; dropping it stops the thread.
pub struct Social {
    tx: UnboundedSender<Command>,
}

impl Social {
    /// Starts the connection on its own thread. Events arrive through `emit`, from that thread.
    pub fn start(creds: Credentials, emit: impl Fn(Event) + Send + Sync + 'static) -> Social {
        let (tx, rx) = unbounded_channel();
        let emit: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(emit);
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                emit(Event::Offline { reason: "could not start the network runtime".into(), retrying: false });
                return;
            };
            rt.block_on(supervise(creds, rx, emit));
        });
        Social { tx }
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Social {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
    }
}

/// Signs in as the app and asks for a game's login token, then disconnects. Blocks; call it off the UI thread.
pub fn fetch_game_token(creds: Credentials, title: u64) -> Result<Secret> {
    let (tx, rx) = std::sync::mpsc::channel();
    let region = creds.region.clone();
    let social = Social::start(creds, move |e| {
        let _ = tx.send(e);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left).map_err(|_| anyhow!("the service took too long to answer"))? {
            Event::Online { .. } => social.send(Command::GameToken { title }),
            Event::SavedLogin(t) => crate::login::save_chat_token(&region, t.expose()),
            Event::GameToken { title: t, token } if t == title => return token.map_err(|e| anyhow!(e)),
            Event::Offline { reason, retrying: false } => bail!(reason),
            _ => {}
        }
    }
}

/// Why a session ended.
enum End {
    Stopped,
    /// Worth another try after a pause.
    Lost(anyhow::Error),
    /// The service refused the saved login; retrying cannot help.
    Refused(String),
}

async fn supervise(creds: Credentials, mut cmds: UnboundedReceiver<Command>, emit: Arc<dyn Fn(Event) + Send + Sync>) {
    let mut wait = 3u64;
    loop {
        let started = std::time::Instant::now();
        match connect_and_run(&creds, &mut cmds, &*emit).await {
            End::Stopped => return,
            End::Refused(reason) => {
                emit(Event::Offline { reason, retrying: false });
                return;
            }
            End::Lost(e) => {
                emit(Event::Offline { reason: format!("{e:#}"), retrying: true });
                if started.elapsed() > Duration::from_secs(120) {
                    wait = 3;
                }
                // Commands sent while offline are dropped; a stop must still be honoured during the pause.
                let sleep = tokio::time::sleep(Duration::from_secs(wait));
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        () = &mut sleep => break,
                        c = cmds.recv() => match c {
                            None | Some(Command::Stop) => return,
                            Some(_) => emit(Event::Failed("not connected".into())),
                        },
                    }
                }
                wait = (wait * 2).min(60);
            }
        }
    }
}

async fn connect_and_run(creds: &Credentials, cmds: &mut UnboundedReceiver<Command>, emit: &(dyn Fn(Event) + Send + Sync)) -> End {
    let mut creds = creds.clone();
    if let Some(t) = creds.token_source.as_ref().and_then(|f| f()) {
        creds.token = t;
    }
    let creds = &creds;
    let tls = match tokio::time::timeout(Duration::from_secs(30), bgs::connect_tls(&creds.region)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return End::Lost(e),
        Err(_) => return End::Lost(anyhow!("the service took too long to answer")),
    };
    run(tls, creds, cmds, emit).await
}

// ---------- frame reader ----------

type Frame = Result<(Header, Vec<u8>)>;

async fn read_frames<R: tokio::io::AsyncRead + Unpin>(mut r: R, out: UnboundedSender<Frame>) {
    loop {
        let one = async {
            let mut len = [0u8; 2];
            r.read_exact(&mut len).await.context("connection to the service closed")?;
            let n = usize::from(len[0]) << 8 | usize::from(len[1]);
            if n == 0 || n > MAX_HEADER {
                bail!("bad header length {n}");
            }
            let mut hb = vec![0u8; n];
            r.read_exact(&mut hb).await.context("connection to the service closed")?;
            let h = Header::parse(&hb)?;
            if h.size > MAX_BODY {
                bail!("frame body too large");
            }
            let mut body = vec![0u8; h.size];
            r.read_exact(&mut body).await.context("connection to the service closed")?;
            Ok((h, body))
        };
        let frame = one.await;
        let failed = frame.is_err();
        if out.send(frame).is_err() || failed {
            return;
        }
    }
}

// ---------- session ----------

enum Pending {
    Silent(&'static str),
    Session,
    Friends,
    Received { first: bool },
    Sent { first: bool },
    WhisperSubscribe,
    SendWhisper { peer: u64 },
    History { peer: u64 },
    GameToken { title: u64 },
    AccountStatus { id: u64 },
    Possessions,
    Favorite { id: u64, on: bool },
    Note { id: u64, note: String },
    /// A presence subscription for these accounts; `split` when it is already the small retry.
    Presence { ids: Vec<u64>, split: bool },
}

struct Conn<W> {
    w: W,
    next_token: u64,
    pending: HashMap<u64, Pending>,
    friends: Vec<Friend>,
    received: Vec<Invite>,
    sent: Vec<Invite>,
    me: u64,
    /// Instance id the service gave this connection.
    ciid: Option<String>,
    presence: HashMap<u64, PresenceState>,
    presence_seen: std::collections::HashSet<u64>,
    /// How many times in a row the service denied opening chat.
    chat_denied: u32,
    calls_noted: std::collections::HashSet<(Option<u32>, u64)>,
}

fn trace(line: std::fmt::Arguments) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("BNET_CLIENT_SOCIAL_TRACE").is_some()) {
        eprintln!("social: {line}");
    }
}

impl<W: AsyncWrite + Unpin> Conn<W> {
    async fn call(&mut self, hash: u32, method: u64, body: &[u8], p: Pending) -> Result<()> {
        let token = self.next_token;
        trace(format_args!("-> {hash:08x} method {method} token {token} ({} bytes)", body.len()));
        self.next_token += 1;
        self.pending.insert(token, p);
        self.w.write_all(&frame_with(method, token, Some(hash), self.ciid.as_deref(), body)).await.context("sending to the service")?;
        Ok(())
    }
}

fn uid_body(field: u32, id: u64) -> Vec<u8> {
    let mut w = Writer::default();
    w.varint(field, id);
    w.0
}

fn continuation(field: u32, c: u64) -> Vec<u8> {
    uid_body(field, c)
}

fn parse_friend(m: &Msg) -> Result<Friend> {
    let battletag = m.opt_string(3)?.unwrap_or_default();
    // Groups are a friend attribute; group 1 is Favorites (0 means it was left again).
    let mut favorite = false;
    for a in m.messages(5)? {
        if a.opt_string(1)?.is_some_and(|n| n.eq_ignore_ascii_case("group_membership")) {
            favorite |= a.opt_message(2)?.and_then(|v| v.opt_uint(6).ok().flatten()).is_some_and(|g| g & 1 == 1);
        }
    }
    // Nothing earlier than 2004 (Battle.net itself) can be a real start; zero means "not set".
    let since = m.opt_uint(6)?.filter(|t| *t > 1_072_915_200);
    // The note is an attribute of the friend (the note field of the record comes back empty).
    let note = attribute_text(m, NOTE_ATTRIBUTE).filter(|n| !n.is_empty()).or(m.opt_string(7)?.filter(|n| !n.is_empty()));
    Ok(Friend { id: m.uint(1, None)?, battletag, name: m.opt_string(4)?, note, since, favorite, real_id: m.opt_uint(2)? == Some(2) })
}

/// The attribute that holds the note kept on a friend.
const NOTE_ATTRIBUTE: &str = "friend_note";

/// The text of a named attribute of a friend record (letter case and underscores do not matter): `None` when the record
/// does not name it, an empty text when it names it with nothing in it.
fn attribute_text(record: &Msg, wanted: &str) -> Option<String> {
    let plain = |s: &str| s.to_ascii_lowercase().replace('_', "");
    record.messages(5).ok()?.iter().find_map(|a| {
        let name = a.opt_string(1).ok().flatten()?;
        (plain(&name) == plain(wanted)).then(|| a.opt_message(2).ok().flatten().and_then(|v| v.opt_string(4).ok().flatten()).unwrap_or_default())
    })
}

/// What a batch of friend records holds, field by field and attribute by attribute: which numbers and kinds there are and
/// in how many records. Only numbers and attribute names, never a value, so the line is safe to share.
fn record_shape(records: &[Msg]) -> String {
    use crate::wire::Value;
    use std::collections::{BTreeMap, BTreeSet};
    let mut fields: BTreeMap<u32, (usize, char)> = BTreeMap::new();
    let mut attrs: BTreeMap<String, (usize, BTreeSet<u32>)> = BTreeMap::new();
    for r in records {
        for (n, values) in &r.f {
            let kind = match values.first() {
                Some(Value::Varint(_)) => 'v',
                Some(Value::Bytes(_)) => 'b',
                _ => 'f',
            };
            let e = fields.entry(*n).or_insert((0, kind));
            e.0 += 1;
        }
        for a in r.messages(5).unwrap_or_default() {
            let name = a.opt_string(1).ok().flatten().unwrap_or_default();
            let e = attrs.entry(name).or_default();
            e.0 += 1;
            if let Ok(Some(v)) = a.opt_message(2) {
                e.1.extend(v.f.keys().copied());
            }
        }
    }
    let fields: Vec<String> = fields.iter().map(|(n, (c, k))| format!("{n}{k}x{c}")).collect();
    let attrs: Vec<String> = attrs.iter().map(|(n, (c, v))| format!("{n:?}x{c} value field {v:?}")).collect();
    format!("{} records; fields [{}]; attributes [{}]", records.len(), fields.join(" "), attrs.join(", "))
}

/// A friend as a change notification describes them. Such a record may leave out what only the list carries (the note,
/// the day the friendship began, the real name, the Favorites group); what the list gave then stays. The note's attribute
/// with an empty text is a removal and is taken as it is.
fn merged(old: Option<&Friend>, mut new: Friend, record: &Msg) -> Friend {
    if let Some(old) = old {
        let names_group = record.messages(5).is_ok_and(|attrs| attrs.iter().any(|a| a.opt_string(1).ok().flatten().is_some_and(|n| n.eq_ignore_ascii_case("group_membership"))));
        if !names_group {
            new.favorite = old.favorite;
        }
        // Only a record that carries a note, or names the note's attribute (empty: removed), changes it.
        let sets_note = attribute_text(record, NOTE_ATTRIBUTE).is_some() || new.note.is_some();
        if !sets_note {
            new.note = old.note.clone();
        }
        if !record.has(6) {
            new.since = old.since;
        }
        if !record.has(4) {
            new.name = old.name.clone();
        }
    }
    new
}

fn user_name(m: &Msg) -> Result<String> {
    Ok(m.opt_string(2)?.filter(|s| !s.is_empty()).or(m.opt_string(3)?).unwrap_or_default())
}

fn parse_received(m: &Msg) -> Result<Invite> {
    let who = m.opt_message(2)?.map(|u| user_name(&u)).transpose()?.unwrap_or_default();
    Ok(Invite { id: m.uint(1, None)?, name: who, note: None })
}

fn parse_sent(m: &Msg) -> Result<Invite> {
    Ok(Invite { id: m.uint(1, None)?, name: m.opt_string(2)?.unwrap_or_default(), note: m.opt_string(7)?.filter(|n| !n.is_empty()) })
}

fn parse_value(m: &Msg) -> Result<Value> {
    Ok(if let Some(v) = m.opt_uint(1)? {
        Value::Bool(v != 0)
    } else if let Some(v) = m.opt_uint(2)? {
        Value::Int(v as i64)
    } else if let Some(v) = m.opt_uint(3)? {
        Value::Float(f64::from_bits(v))
    } else if let Some(s) = m.opt_string(4).ok().flatten() {
        Value::Text(s)
    } else if let Some(b) = m.opt_bytes(5)? {
        Value::Blob(b.to_vec())
    } else if let Some(v) = m.opt_uint(6)? {
        Value::Uint(v)
    } else {
        Value::None
    })
}

fn parse_presence(state: &Msg) -> Result<(u64, Vec<Field>)> {
    let account = state.uint(1, None)?;
    let mut fields = Vec::new();
    for f in state.messages(3)? {
        let key = f.opt_message(1)?.unwrap_or_default();
        let value = match f.opt_message(2)? {
            Some(v) => parse_value(&v)?,
            None => Value::None,
        };
        fields.push(Field {
            title: key.opt_uint(1)?.unwrap_or(0) as u32,
            group: key.opt_uint(2)?.unwrap_or(0) as u32,
            field: key.opt_uint(3)?.unwrap_or(0) as u32,
            unique: key.opt_uint(4)?.unwrap_or(0),
            value,
            deleted: f.opt_uint(3)?.unwrap_or(0) != 0,
        });
    }
    Ok((account, fields))
}

fn parse_whisper(w: &Msg, peer_of: impl Fn(u64, u64) -> u64) -> Result<Chat> {
    let id = w.opt_message(1)?.unwrap_or_default();
    let (from, to) = (w.opt_uint(2)?.unwrap_or(0), w.opt_uint(3)?.unwrap_or(0));
    let mut text = w.opt_string(5)?.unwrap_or_default();
    if text.len() > MAX_TEXT * 4 {
        text.truncate(text.floor_char_boundary(MAX_TEXT * 4));
    }
    Ok(Chat { peer: peer_of(from, to), from, text, time_us: id.opt_uint(1)?.unwrap_or(0), position: id.opt_uint(2)?.unwrap_or(0) })
}

async fn run<S>(stream: S, creds: &Credentials, cmds: &mut UnboundedReceiver<Command>, emit: &(dyn Fn(Event) + Send + Sync)) -> End
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let me: u64 = match creds.token.rsplit('-').next().and_then(|s| s.parse().ok()).filter(|&o| o > 0) {
        Some(m) => m,
        None => return End::Refused("the saved login has no account number".into()),
    };
    let (r, w) = tokio::io::split(stream);
    let (ftx, mut frx) = unbounded_channel::<Frame>();
    let reader = tokio::spawn(read_frames(r, ftx));
    let mut c = Conn { w, next_token: 1, pending: HashMap::new(), friends: vec![], received: vec![], sent: vec![], me, ciid: None, presence: HashMap::new(), presence_seen: Default::default(), chat_denied: 0, calls_noted: Default::default() };
    let end = session(&mut c, creds, cmds, &mut frx, emit).await;
    reader.abort();
    end
}

async fn next_frame(frx: &mut UnboundedReceiver<Frame>) -> Result<(Header, Vec<u8>)> {
    frx.recv().await.unwrap_or_else(|| Err(anyhow!("connection to the service closed")))
}

async fn session<W: AsyncWrite + Unpin>(c: &mut Conn<W>, creds: &Credentials, cmds: &mut UnboundedReceiver<Command>, frx: &mut UnboundedReceiver<Frame>, emit: &(dyn Fn(Event) + Send + Sync)) -> End {
    macro_rules! lost {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => return End::Lost(e.into()),
            }
        };
    }
    // Connect, bindless.
    let mut connect = Writer::default();
    connect.varint(3, 1);
    lost!(c.w.write_all(&frame(1, 0, None, &connect.0)).await);
    let (h, reply) = lost!(tokio::time::timeout(Duration::from_secs(20), next_frame(frx)).await.map_err(|_| anyhow!("the service took too long to answer")).and_then(|r| r));
    c.ciid = Msg::parse(&reply).ok().and_then(|m| m.opt_string(9).ok().flatten()).filter(|s| s.len() <= 128 && s.chars().all(|ch| ch.is_ascii_graphic()));
    trace(format_args!("connected, instance id {}", if c.ciid.is_some() { "present" } else { "absent" }));
    if h.status != 0 {
        return End::Lost(anyhow!("the service refused the connection (status {})", h.status));
    }

    let mut logon = Writer::default();
    logon.varint(1, creds.program);
    logon.string(2, &creds.platform);
    logon.string(3, &creds.locale);
    logon.varint(4, creds.build);
    logon.message(10, |w| {
        w.string(1, &creds.token);
        // The official client sends the name and where the account is from, and leaves the other fields out.
        if let Some(email) = &creds.email {
            w.string(10, email);
            w.string(12, "BNET");
        }
    });
    lost!(c.call(SVC_AUTHENTICATION, 1, &logon.0, Pending::Silent("logon")).await);

    let battletag;
    let ticket;
    let game_account: Option<Vec<u8>>;
    let mut logon_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut keepalive = tokio::time::interval(KEEPALIVE_EVERY);
    keepalive.tick().await;
    loop {
        let (h, body) = lost!(tokio::time::timeout_at(logon_deadline, next_frame(frx)).await.map_err(|_| anyhow!("the service took too long to log in")).and_then(|r| r));
        trace(format_args!("<- (logon) service {} hash {:?} method {} token {} status {}", h.service, h.hash, h.method & 0x3fff_ffff, h.token, h.status));
        // The service wants a web security check, which the login window answers; the connection waits meanwhile.
        if !h.is_response() && h.method & 0x3fff_ffff == 4 && matches!(h.hash, Some(SVC_AUTH_LISTENER | SVC_AUTH_LISTENER_NAME)) {
            let field = |n| Msg::parse(&body).ok().and_then(|m| m.opt_bytes(n).ok().flatten().map(|b| String::from_utf8_lossy(b).into_owned())).unwrap_or_default();
            let url = field(3);
            emit(Event::Diag(format!("security check type {}: {}", field(2), url_shape(&url))));
            let Some(solve) = creds.challenge.clone().filter(|_| trusted_challenge_url(&url)) else {
                return End::Refused("the service wants a security check this client cannot do; log in again".into());
            };
            emit(Event::Verifying);
            let mut window = tokio::task::spawn_blocking(move || solve(&url));
            let token = loop {
                tokio::select! {
                    r = &mut window => break r,
                    _ = keepalive.tick() => {
                        let t = c.next_token;
                        c.next_token += 1;
                        lost!(c.w.write_all(&frame(5, t, Some(SVC_CONNECTION), &[])).await);
                    }
                }
            };
            let token = match token {
                Ok(Ok(t)) => t,
                Ok(Err(e)) => return End::Refused(format!("the security check was not completed: {e:#}")),
                Err(e) => return End::Lost(anyhow!("security check: {e}")),
            };
            // The same call the app makes: hand the service the token the check ended with.
            let mut verify = Writer::default();
            verify.bytes(1, token.as_bytes());
            lost!(c.call(SVC_AUTHENTICATION, 2, &verify.0, Pending::Silent("security check")).await);
            logon_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            continue;
        }
        if h.is_response() {
            c.pending.remove(&h.token);
            if h.status != 0 {
                return End::Refused(format!("the service refused the saved login (status {}); log in again", h.status));
            }
            continue;
        }
        if matches!(h.hash, Some(SVC_AUTH_LISTENER | SVC_AUTH_LISTENER_NAME)) && h.method & 0x3fff_ffff == 1 {
            let result = lost!(Msg::parse(&body));
            let status = lost!(result.uint(1, Some(0)));
            if status != 0 {
                return End::Refused(format!("the service refused the saved login (status {status}); log in again"));
            }
            let record = lost!(result.message(2));
            if lost!(record.uint(1, None)) != c.me {
                return End::Refused("the service signed in as a different account".into());
            }
            game_account = record.repeated_bytes(2).ok().and_then(|v| v.first().map(|b| b.to_vec()));
            ticket = record.opt_bytes(7).ok().flatten().and_then(|b| crate::login::parse_token(std::str::from_utf8(b).ok()?).ok());
            battletag = record.bytes(3).ok().filter(|b| b.len() <= 256).and_then(|b| std::str::from_utf8(b).ok()).and_then(bgs::valid_battletag);
            break;
        }
    }
    emit(Event::Online { account: c.me, battletag });
    emit(Event::Diag(format!("login for the next start: {}", match &ticket { None => "none", Some(t) if *t == creds.token => "the same", Some(_) => "a new one" })));
    if let Some(t) = ticket {
        emit(Event::SavedLogin(Secret(t)));
    }

    // The app opens a session for the game account the logon names; presence and chat are routed through its instance id.
    let mut create = Writer::default();
    if let Some(g) = game_account.as_deref() {
        create.bytes(1, g);
    }
    lost!(c.call(SVC_SESSION, 1, &create.0, Pending::Session).await);

    loop {
        tokio::select! {
            f = next_frame(frx) => {
                let (h, body) = lost!(f);
                if let Err(e) = handle(c, &h, &body, emit).await {
                    if let Some(end) = e.downcast_ref::<Closed>() {
                        return End::Lost(anyhow!("{}", end.0));
                    }
                    if let Some(d) = e.downcast_ref::<Disabled>() {
                        return End::Refused(d.to_string());
                    }
                    emit(Event::Failed(format!("{e:#}")));
                }
            }
            cmd = cmds.recv() => match cmd {
                None | Some(Command::Stop) => {
                    // Courtesy goodbye; the server drops the session either way.
                    let mut w = Writer::default();
                    w.varint(1, 0);
                    let _ = c.w.write_all(&frame(7, 0, Some(SVC_CONNECTION), &w.0)).await;
                    return End::Stopped;
                }
                Some(cmd) => {
                    if let Err(e) = command(c, cmd).await {
                        return End::Lost(e);
                    }
                }
            },
            _ = keepalive.tick() => {
                let token = c.next_token;
                c.next_token += 1;
                lost!(c.w.write_all(&frame(5, token, Some(SVC_CONNECTION), &[])).await);
                if c.chat_denied > 0 {
                    lost!(c.call(SVC_WHISPER, 1, &[], Pending::WhisperSubscribe).await);
                }
            }
        }
    }
}

/// Only Blizzard's own login pages are opened for a security check.
fn trusted_challenge_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.contains('@') && (host.ends_with(".battle.net") || host.ends_with(".battlenet.com.cn"))
}

/// An address for the log: its path without ids, and only the names of its parameters.
fn url_shape(url: &str) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let path: Vec<&str> = path.split('/').map(|p| if p.len() > 24 && !p.contains('.') { "<id>" } else { p }).collect();
    let names: Vec<&str> = query.split('&').filter_map(|p| p.split('=').next()).filter(|n| !n.is_empty()).collect();
    format!("{} [{}]", path.join("/"), names.join(" "))
}

fn friends_request(cont: u64) -> Vec<u8> {
    let mut w = Writer::default();
    w.message(1, |o| {
        o.varint(1, 1);
        o.varint(2, 1);
    });
    if cont != 0 {
        w.varint(2, cont);
    }
    w.0
}

async fn command<W: AsyncWrite + Unpin>(c: &mut Conn<W>, cmd: Command) -> Result<()> {
    match cmd {
        Command::Send { to, text } => {
            let mut w = Writer::default();
            w.varint(1, to);
            w.message(2, |o| o.string(1, &text));
            c.call(SVC_WHISPER, 4, &w.0, Pending::SendWhisper { peer: to }).await
        }
        Command::History { peer } => {
            let mut w = Writer::default();
            w.varint(1, peer);
            w.message(2, |o| {
                o.varint(3, 50);
                o.varint(4, 0);
            });
            c.call(SVC_WHISPER, 3, &w.0, Pending::History { peer }).await
        }
        Command::Typing { peer, typing } => {
            let mut w = Writer::default();
            w.varint(1, peer);
            w.varint(2, if typing { 0 } else { 1 });
            c.call(SVC_WHISPER, 7, &w.0, Pending::Silent("typing")).await
        }
        Command::MarkRead { peer } => c.call(SVC_WHISPER, 5, &uid_body(1, peer), Pending::Silent("mark read")).await,
        Command::SetFavorite { id, on } => {
            let mut w = Writer::default();
            w.varint(1, id);
            // The service keeps the group under two names; both are set so they never disagree.
            w.message(2, |o| {
                for name in ["group_membership", "GroupMembership"] {
                    o.message(1, |a| {
                        a.string(1, name);
                        a.message(2, |v| v.varint(6, u64::from(on)));
                    });
                }
            });
            c.call(SVC_FRIENDS, 14, &w.0, Pending::Favorite { id, on }).await
        }
        Command::SetNote { id, note } => {
            let mut w = Writer::default();
            w.varint(1, id);
            // The note is an attribute of the friend, as the official client keeps it.
            w.message(2, |o| {
                o.message(1, |a| {
                    a.string(1, NOTE_ATTRIBUTE);
                    a.message(2, |v| v.string(4, &note));
                });
            });
            c.call(SVC_FRIENDS, 14, &w.0, Pending::Note { id, note }).await
        }
        Command::RealId { id } => {
            let mut w = Writer::default();
            w.message(1, |t| t.varint(10, id));
            w.message(2, |o| o.varint(1, 2));
            c.call(SVC_FRIENDS, 8, &w.0, Pending::Silent("Real ID request")).await
        }
        Command::AddFriend { battletag } => {
            let mut w = Writer::default();
            w.message(1, |t| t.string(12, &battletag));
            w.message(2, |o| o.varint(1, 1));
            c.call(SVC_FRIENDS, 8, &w.0, Pending::Silent("friend request")).await
        }
        Command::Accept { id, level } => {
            let mut w = Writer::default();
            w.varint(1, id);
            w.message(2, |o| o.varint(1, u64::from(level.max(1))));
            c.call(SVC_FRIENDS, 9, &w.0, Pending::Silent("accept")).await
        }
        Command::Decline { id } => c.call(SVC_FRIENDS, 12, &uid_body(1, id), Pending::Silent("decline")).await,
        Command::Revoke { id } => c.call(SVC_FRIENDS, 10, &uid_body(1, id), Pending::Silent("withdraw")).await,
        Command::Remove { account } => c.call(SVC_FRIENDS, 13, &uid_body(1, account), Pending::Silent("remove friend")).await,
        Command::SetAvatar { id } => {
            let mut w = Writer::default();
            w.message(1, |u| {
                u.message(1, |k| {
                    k.varint(1, u64::from(TITLE_BN));
                    k.varint(2, 1);
                    k.varint(3, u64::from(ACCOUNT_AVATAR));
                });
                u.message(2, |v| v.varint(6, u64::from(id)));
            });
            c.call(SVC_PRESENCE, 6, &w.0, Pending::Silent("avatar change")).await
        }
        Command::SetStatus(st) => {
            let flag = |w: &mut Writer, field: u32, on: bool| {
                w.message(1, |u| {
                    u.message(1, |k| {
                        k.varint(1, u64::from(TITLE_BN));
                        k.varint(2, 1);
                        k.varint(3, u64::from(field));
                    });
                    u.message(2, |v| v.varint(1, u64::from(on)));
                });
            };
            let mut w = Writer::default();
            flag(&mut w, ACCOUNT_AWAY, st == Status::Away);
            flag(&mut w, ACCOUNT_BUSY, st == Status::Busy);
            flag(&mut w, ACCOUNT_APPEAR_OFFLINE, st == Status::Offline);
            c.call(SVC_PRESENCE, 6, &w.0, Pending::Silent("status change")).await
        }
        Command::GameToken { title } => c.call(SVC_AUTHENTICATION, 3, &uid_body(1, title), Pending::GameToken { title }).await,
        Command::AccountStatus { id, program, region } => {
            let mut w = Writer::default();
            // The game account as an entity: kind 2, the region and the program in the high half, its number in the low.
            w.message(2, |e| {
                e.fixed64(1, 0x0200_0000_0000_0000 | region << 32 | program);
                e.fixed64(2, id);
            });
            // Ask for the level, the game time and the status.
            w.message(10, |o| {
                o.varint(2, 1);
                o.varint(3, 1);
                o.varint(4, 1);
            });
            c.call(SVC_ACCOUNT, 31, &w.0, Pending::AccountStatus { id }).await
        }
        Command::Possessions => {
            let mut w = Writer::default();
            let me = c.me;
            // The account as an entity: kind 1 in the high half, its number in the low.
            w.message(1, |e| {
                e.fixed64(1, 0x0100_0000_0000_0000);
                e.fixed64(2, me);
            });
            // Ask for the account's licenses, those of its game accounts, and the list of game accounts.
            w.message(10, |o| {
                o.varint(2, 1);
                o.varint(6, 1);
                o.varint(8, 1);
            });
            c.call(SVC_ACCOUNT, 30, &w.0, Pending::Possessions).await
        }
        Command::Stop => Ok(()),
    }
}

#[derive(Debug)]
struct Closed(String);
impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Closed {}

async fn handle<W: AsyncWrite + Unpin>(c: &mut Conn<W>, h: &Header, body: &[u8], emit: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    trace(format_args!("<- service {} hash {:?} method {} token {} status {} ({} bytes) {}", h.service, h.hash, h.method & 0x3fff_ffff, h.token, h.status, body.len(), h.reason.as_deref().unwrap_or("")));
    if h.is_response() {
        let Some(p) = c.pending.remove(&h.token) else { return Ok(()) };
        return response(c, p, h.status, body, emit).await;
    }
    let method = h.method & 0x3fff_ffff;
    match h.hash {
        Some(x) if SVC_FRIENDS_LISTENER.contains(&x) => friends_note(c, method, body, emit).await,
        Some(x) if SVC_PRESENCE_LISTENER.contains(&x) => presence_note(c, method, body, emit),
        Some(x) if SVC_WHISPER_LISTENER.contains(&x) => whisper_note(c.me, method, body, emit),
        // Connection service: the server hanging up.
        None | Some(SVC_CONNECTION) if h.service == 0 && method == 4 => {
            let m = Msg::parse(body)?;
            let why = m.opt_string(2).ok().flatten().unwrap_or_else(|| format!("code {}", m.uint(1, Some(0)).unwrap_or(0)));
            Err(Closed(format!("the service closed the connection: {why}")).into())
        }
        // The server asks whether anyone is there and hangs up on a client that stays silent.
        None | Some(SVC_CONNECTION) if h.service == 0 && method == 3 => {
            let ask = Msg::parse(body)?;
            let mut w = Writer::default();
            if let Some(time) = ask.opt_uint(1)? {
                w.fixed64(1, time);
            }
            if let Some(payload) = ask.opt_bytes(3)? {
                w.bytes(2, payload);
            }
            c.w.write_all(&reply(h.token, 0, &w.0)).await.context("sending to the service")?;
            note_call(c, h, "answered", emit);
            Ok(())
        }
        _ => {
            note_call(c, h, "not answered", emit);
            Ok(())
        }
    }
}

/// Logs the first of each kind of call the server makes that is not friends, presence or chat.
fn note_call<W>(c: &mut Conn<W>, h: &Header, what: &str, emit: &(dyn Fn(Event) + Send + Sync)) {
    let call = (h.hash, h.method & 0x3fff_ffff);
    if c.calls_noted.insert(call) {
        emit(Event::Diag(format!("the service called {:08x} method {}: {what}", call.0.unwrap_or(0), call.1)));
    }
}

/// The service switched this method off for the signed-in client; retrying cannot change that.
#[derive(Debug)]
struct Disabled(&'static str);
impl std::fmt::Display for Disabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the service does not allow {} for this client", self.0)
    }
}
impl std::error::Error for Disabled {}

const METHOD_DISABLED: u64 = 3025;

fn status_error(what: &'static str, status: u64) -> anyhow::Error {
    if status == METHOD_DISABLED { Disabled(what).into() } else { anyhow!("{what} failed (status {status})") }
}

async fn response<W: AsyncWrite + Unpin>(c: &mut Conn<W>, p: Pending, status: u64, body: &[u8], emit: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    match p {
        Pending::GameToken { title } => {
            let token = if status != 0 {
                Err(format!("the service would not make a game login (status {status})"))
            } else {
                Msg::parse(body)
                    .and_then(|m| m.opt_bytes(1).map(|b| b.map(<[u8]>::to_vec)))
                    .ok()
                    .flatten()
                    .and_then(|b| String::from_utf8(b).ok())
                    .filter(|t| t.len() <= 256 && t.chars().all(|ch| ch.is_ascii_graphic()))
                    .map(Secret)
                    .ok_or_else(|| "the service returned an unusable game login".to_string())
            };
            emit(Event::GameToken { title, token });
        }
        Pending::AccountStatus { id } => {
            let status = if status != 0 { Err(format!("status {status}")) } else { AccountStatus::parse(body).map_err(|e| format!("{e:#}")) };
            emit(Event::AccountStatus { id, status });
        }
        Pending::Possessions => {
            emit(Event::Possessions(if status != 0 { Err(format!("status {status}")) } else { Possessions::parse(body).map_err(|e| format!("{e:#}")) }));
        }
        Pending::Session => {
            if status != 0 {
                emit(Event::Failed(format!("opening a session failed (status {status}); chat may be limited")));
            } else {
                let m = Msg::parse(body)?;
                if let Some(id) = m.opt_message(1)?.map(|s| s.opt_string(3)).transpose()?.flatten().filter(|i| i.len() <= 128 && i.chars().all(|ch| ch.is_ascii_graphic())) {
                    c.ciid = Some(id);
                }
            }
            // What the app asks for once the session exists.
            c.call(SVC_FRIENDS, 1, &[], Pending::Silent("friends subscribe")).await?;
            c.call(SVC_FRIENDS, 5, &friends_request(0), Pending::Friends).await?;
            c.call(SVC_FRIENDS, 4, &[], Pending::Received { first: true }).await?;
            c.call(SVC_FRIENDS, 3, &[], Pending::Sent { first: true }).await?;
        }
        Pending::Silent(what) => {
            if status != 0 {
                return Err(status_error(what, status));
            }
        }
        Pending::Presence { ids, split } => {
            if status == 0 {
                return Ok(());
            }
            if split || ids.len() <= PRESENCE_RETRY_CHUNK {
                return Err(anyhow!("presence of {} friends failed (status {status})", ids.len()));
            }
            for part in ids.chunks(PRESENCE_RETRY_CHUNK) {
                presence_call(c, part, true).await?;
            }
        }
        Pending::Favorite { id, on } => {
            if status != 0 {
                return Err(status_error("changing favorites", status));
            }
            if let Some(f) = c.friends.iter_mut().find(|f| f.id == id) {
                f.favorite = on;
                emit(Event::FriendAdded(f.clone()));
            }
        }
        Pending::Note { id, note } => {
            if status != 0 {
                return Err(status_error("saving the note", status));
            }
            if let Some(f) = c.friends.iter_mut().find(|f| f.id == id) {
                f.note = Some(note).filter(|n| !n.is_empty());
                emit(Event::FriendAdded(f.clone()));
            }
        }
        Pending::Friends => {
            if status != 0 {
                return Err(status_error("loading friends", status));
            }
            let m = Msg::parse(body)?;
            let records = m.messages(1)?;
            emit(Event::Diag(format!("friends page: {}", record_shape(&records))));
            for f in &records {
                c.friends.push(parse_friend(f)?);
            }
            let cont = m.opt_uint(2)?.unwrap_or(0);
            if cont != 0 && c.friends.len() < MAX_PAGES * 200 {
                c.call(SVC_FRIENDS, 5, &friends_request(cont), Pending::Friends).await?;
            } else {
                emit(Event::Friends(c.friends.clone()));
                subscribe_presence(c).await?;
                c.call(SVC_WHISPER, 1, &[], Pending::WhisperSubscribe).await?;
            }
        }
        Pending::Received { first } | Pending::Sent { first } if status != 0 => {
            let _ = first;
            return Err(status_error("loading invitations", status));
        }
        Pending::Received { first } => {
            let m = Msg::parse(body)?;
            if first {
                c.received.clear();
            }
            for i in m.messages(1)? {
                c.received.push(parse_received(&i)?);
            }
            let cont = m.opt_uint(2)?.unwrap_or(0);
            if cont != 0 && c.received.len() < MAX_PAGES * 100 {
                c.call(SVC_FRIENDS, 4, &continuation(1, cont), Pending::Received { first: false }).await?;
            } else {
                emit(Event::Received(c.received.clone()));
            }
        }
        Pending::Sent { first } => {
            let m = Msg::parse(body)?;
            if first {
                c.sent.clear();
            }
            for i in m.messages(1)? {
                c.sent.push(parse_sent(&i)?);
            }
            let cont = m.opt_uint(2)?.unwrap_or(0);
            if cont != 0 && c.sent.len() < MAX_PAGES * 100 {
                c.call(SVC_FRIENDS, 3, &continuation(1, cont), Pending::Sent { first: false }).await?;
            } else {
                emit(Event::Sent(c.sent.clone()));
            }
        }
        Pending::WhisperSubscribe => {
            if status != 0 {
                let e = status_error("opening chat", status);
                c.chat_denied += 1;
                // Seen right after a sign-in; the next keep-alive asks again, so only a lasting refusal is worth a message.
                if e.is::<Disabled>() || c.chat_denied == 3 {
                    return Err(e);
                }
                // The log is short: a refusal that stays must not fill it.
                if c.chat_denied < 3 {
                    emit(Event::Diag(format!("{e:#}, try {}", c.chat_denied)));
                }
                return Ok(());
            }
            c.chat_denied = 0;
            let m = Msg::parse(body)?;
            let mut convs = Vec::new();
            for v in m.messages(1)? {
                if let Some(id) = v.opt_uint(1)? {
                    convs.push((id, v.opt_string(3)?.unwrap_or_default()));
                }
            }
            // A view whose newest message is later than what was read has unread messages.
            let unread: Vec<(u64, u64)> = m
                .messages(1)?
                .iter()
                .filter_map(|v| {
                    let id = v.opt_uint(1).ok().flatten()?;
                    let marker = v.opt_message(2).ok().flatten()?;
                    let (read, last) = (marker.opt_uint(1).ok().flatten().unwrap_or(0), marker.opt_uint(2).ok().flatten().unwrap_or(0));
                    (last > read).then_some((id, read))
                })
                .collect();
            emit(Event::Unread(unread));
            let last: Vec<(u64, u64)> = m
                .messages(1)?
                .iter()
                .filter_map(|v| Some((v.opt_uint(1).ok().flatten()?, v.opt_message(2).ok().flatten()?.opt_uint(2).ok().flatten().filter(|t| *t > 0)?)))
                .collect();
            emit(Event::LastMessages(last));
            emit(Event::Conversations(convs));
        }
        Pending::SendWhisper { peer } => {
            if status != 0 {
                return Err(anyhow!("the message was not delivered (status {status})"));
            }
            let m = Msg::parse(body)?;
            if let Some(w) = m.opt_message(1)? {
                let me = c.me;
                emit(Event::Whisper(parse_whisper(&w, |_, _| peer).map(|mut x| {
                    x.from = me;
                    x
                })?));
            }
        }
        Pending::History { peer } => {
            if status != 0 {
                return Err(status_error("loading the conversation", status));
            }
            let m = Msg::parse(body)?;
            let mut v = Vec::new();
            for w in m.messages(1)? {
                v.push(parse_whisper(&w, |_, _| peer)?);
            }
            v.sort_by_key(|x| (x.time_us, x.position));
            emit(Event::History { peer, messages: v });
        }
    }
    Ok(())
}

async fn subscribe_presence<W: AsyncWrite + Unpin>(c: &mut Conn<W>) -> Result<()> {
    // The account's own presence too, for its avatar.
    let ids: Vec<u64> = std::iter::once(c.me).chain(c.friends.iter().map(|f| f.id)).collect();
    for chunk in ids.chunks(PRESENCE_CHUNK) {
        presence_call(c, chunk, false).await?;
    }
    Ok(())
}

async fn presence_call<W: AsyncWrite + Unpin>(c: &mut Conn<W>, ids: &[u64], split: bool) -> Result<()> {
    // Packed: the field is declared `[packed = true]`.
    let mut packed = Writer::default();
    for id in ids {
        packed.varint_raw(*id);
    }
    let mut w = Writer::default();
    w.bytes(1, &packed.0);
    c.call(SVC_PRESENCE, 3, &w.0, Pending::Presence { ids: ids.to_vec(), split }).await
}

async fn friends_note<W: AsyncWrite + Unpin>(c: &mut Conn<W>, method: u64, body: &[u8], emit: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    let m = Msg::parse(body)?;
    match method {
        1 => {
            // The first few, to see what a notification carries.
            static SHOWN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let records = m.messages(2)?;
            if SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                emit(Event::Diag(format!("friend notification: {}", record_shape(&records))));
            }
            // A list that is still loading asks for everyone's presence at its end.
            let loading = c.pending.values().any(|p| matches!(p, Pending::Friends));
            let mut added = vec![];
            for record in records {
                let new = parse_friend(&record)?;
                let known = c.friends.iter().find(|x| x.id == new.id);
                if known.is_none() && !loading {
                    added.push(new.id);
                }
                let f = merged(known, new, &record);
                c.friends.retain(|x| x.id != f.id);
                c.friends.push(f.clone());
                emit(Event::FriendAdded(f));
            }
            if !added.is_empty() {
                presence_call(c, &added, false).await?;
            }
        }
        2 => {
            for a in m.messages(2)? {
                let id = a.uint(1, None)?;
                c.friends.retain(|f| f.id != id);
                // Added again, their presence counts as news.
                c.presence.remove(&id);
                c.presence_seen.remove(&id);
                emit(Event::FriendRemoved(id));
            }
        }
        3 => {
            for i in m.messages(2)? {
                emit(Event::ReceivedAdded(parse_received(&i)?));
            }
        }
        4 => {
            for a in m.messages(2)? {
                emit(Event::ReceivedRemoved(a.uint(1, None)?));
            }
        }
        5 => {
            for i in m.messages(2)? {
                emit(Event::SentAdded(parse_sent(&i)?));
            }
        }
        6 => {
            for a in m.messages(2)? {
                emit(Event::SentRemoved(a.uint(1, None)?));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Presence of the Battle.net account (title "BN", group 1): state, online game accounts and the activity text.
const TITLE_BN: u32 = 0x424e;
/// What is known of an account's presence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PresenceState {
    status: Status,
    activity: Option<String>,
    /// Id in Blizzard's avatar list.
    avatar: Option<u32>,
    /// When the account was last online, in microseconds since 1970.
    last_online: Option<u64>,
    /// Program of each online game account (`App` for the launcher itself), by game account.
    programs: std::collections::BTreeMap<u64, String>,
    /// Programs of the online game accounts as the account itself lists them. Per game account fields are not always
    /// sent for every friend, this list is.
    online_programs: Vec<String>,
}

/// Program codes of the games (as opposed to the launcher itself or other Battle.net clients, which also appear as
/// online game accounts). Anything not listed is not shown as a game.
pub fn is_game_program(code: &str) -> bool {
    const GAMES: &[&str] = &[
        "WoW", "WoWC", "WoWB", "WoWT", "D3", "D2", "OSI", "Fen", "W3", "W2", "W1", "S1", "S2", "Pro", "Hero", "WTCG", "ANBS", "ODIN", "ZEUS", "VIPR", "FORE", "LAZR", "AUKS", "AQUA", "ARIS", "SCOR", "LBRA", "WLBY", "RTRO", "GRY", "ANBS",
    ];
    GAMES.iter().any(|g| g.eq_ignore_ascii_case(code)) || crate::catalog::CATALOG.iter().any(|e| e.program.eq_ignore_ascii_case(code))
}

impl PresenceState {
    /// The game being played, if any game account is in a game rather than only the launcher.
    fn game(&self) -> Option<String> {
        self.programs.values().chain(&self.online_programs).find(|p| is_game_program(p)).cloned()
    }
}

/// The program code behind a title id: its letters, as in 0x576F57 for "WoW".
fn title_code(title: u64) -> Option<String> {
    let bytes = (title as u32).to_be_bytes();
    let code = bytes.iter().skip_while(|b| **b == 0).copied().collect::<Vec<_>>();
    (!code.is_empty() && code.iter().all(u8::is_ascii_alphanumeric)).then(|| String::from_utf8_lossy(&code).into_owned())
}

/// The programs in an "online game accounts" value: a list of game accounts, each with a handle of id, program and region.
fn online_programs(blob: &[u8]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for account in Msg::parse(blob)?.messages(1)? {
        if let Some(code) = account.opt_message(1)?.and_then(|h| h.opt_uint(2).ok().flatten()).and_then(title_code) {
            out.push(code);
        }
    }
    Ok(out)
}

const ACCOUNT_AVATAR: u32 = 13;
/// Group 2 holds the fields of each game account; this one is its program.
const GAME_PROGRAM: u32 = 21;
const ACCOUNT_LAST_ONLINE: u32 = 6;
const ACCOUNT_ONLINE_GAMES: u32 = 20;
const ACCOUNT_STATE: u32 = 22;
const ACCOUNT_ACTIVITY: u32 = 25;
const ACCOUNT_AWAY: u32 = 12;
const ACCOUNT_BUSY: u32 = 11;
const ACCOUNT_APPEAR_OFFLINE: u32 = 7;

fn apply_presence(cur: &mut PresenceState, fields: &[Field]) {
    for f in fields.iter().filter(|f| f.title == TITLE_BN && f.group == 2 && f.field == GAME_PROGRAM) {
        match &f.value {
            Value::Text(t) if !f.deleted && !t.is_empty() && t.len() <= 16 && t.chars().all(|c| c.is_ascii_alphanumeric()) => {
                cur.programs.insert(f.unique, t.clone());
            }
            _ => {
                cur.programs.remove(&f.unique);
            }
        }
    }
    for f in fields.iter().filter(|f| f.title == TITLE_BN && f.group == 1) {
        match (f.field, &f.value) {
            (ACCOUNT_STATE, Value::Uint(v)) if !f.deleted => {
                cur.status = match v {
                    1 => Status::Online,
                    2 => Status::Away,
                    3 => Status::Busy,
                    _ => Status::Offline,
                }
            }
            // An empty list of online game accounts means the account is offline.
            (ACCOUNT_ONLINE_GAMES, v) if f.deleted || matches!(v, Value::Blob(b) if b.is_empty()) => {
                cur.status = Status::Offline;
                cur.activity = None;
                cur.programs.clear();
                cur.online_programs.clear();
            }
            (ACCOUNT_ONLINE_GAMES, Value::Blob(b)) => {
                if let Ok(list) = online_programs(b) {
                    cur.online_programs = list;
                }
            }
            (ACCOUNT_ACTIVITY, Value::Text(t)) if !f.deleted => cur.activity = Some(t.clone()).filter(|t| !t.is_empty() && t.len() <= 200),
            (ACCOUNT_ACTIVITY, _) => cur.activity = None,
            (ACCOUNT_AVATAR, Value::Uint(v)) if !f.deleted => cur.avatar = u32::try_from(*v).ok().filter(|v| *v > 0),
            (ACCOUNT_LAST_ONLINE, Value::Int(v)) if !f.deleted => cur.last_online = u64::try_from(*v).ok().filter(|v| *v > 0),
            _ => {}
        }
    }
    if cur.status == Status::Offline {
        cur.activity = None;
    }
}

fn presence_note<W>(c: &mut Conn<W>, method: u64, body: &[u8], emit: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    if method != 1 {
        return Ok(());
    }
    let m = Msg::parse(body)?;
    for s in m.messages(2)? {
        let (account, fields) = parse_presence(&s)?;
        let first = c.presence_seen.insert(account);
        let cur = c.presence.entry(account).or_default();
        let before = cur.clone();
        apply_presence(cur, &fields);
        if first || *cur != before {
            emit(Event::Presence { account, status: cur.status, activity: cur.activity.clone(), avatar: cur.avatar, last_online: cur.last_online, game: cur.game() });
        }
    }
    Ok(())
}

fn whisper_note(me: u64, method: u64, body: &[u8], emit: &(dyn Fn(Event) + Send + Sync)) -> Result<()> {
    let m = Msg::parse(body)?;
    match method {
        // Incoming whisper, or one of ours sent from another device.
        1 | 2 => {
            if let Some(w) = m.opt_message(2)? {
                let chat = parse_whisper(&w, |from, to| if from == me { to } else { from })?;
                emit(Event::Whisper(chat));
            }
        }
        6 => {
            let peer = m.opt_uint(2)?.unwrap_or(0);
            if peer != 0 {
                emit(Event::Typing { peer, typing: m.opt_uint(3)?.unwrap_or(1) == 0 });
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_banned_account_and_its_game_time_are_read_from_the_state() {
        let mut w = Writer::default();
        w.message(1, |state| {
            state.message(2, |t| {
                t.varint(5, 1_800_000_000);
                t.varint(6, 1);
                t.varint(7, 1);
            });
            state.message(3, |g| {
                g.varint(5, 1);
                g.varint(8, 1);
            });
            state.message(1, |l| {
                l.varint(4, 1);
                for id in [11488, 1106089] {
                    l.message(10, |lic| lic.varint(1, id));
                }
            });
        });
        let s = AccountStatus::parse(&w.0).unwrap();
        assert!(s.trial);
        assert_eq!(s.licenses, [11488, 1106089]);
        assert!(s.banned && s.locked && !s.suspended);
        assert_eq!((s.play_time_expires, s.subscription, s.recurring), (Some(1_800_000_000), true, true));
        // An answer with nothing in it is an account in good standing.
        assert_eq!(AccountStatus::parse(&[]).unwrap(), AccountStatus::default());
    }

    #[test]
    fn licenses_and_games_are_read_from_the_account_state() {
        let handle = |h: &mut Writer, program: &[u8; 4]| {
            // Two fixed32 fields, the game account's number and its program.
            h.varint_raw(1 << 3 | 5);
            h.0.extend_from_slice(&7u32.to_le_bytes());
            h.varint_raw(2 << 3 | 5);
            h.0.extend_from_slice(&u32::from_be_bytes(*program).to_le_bytes());
            h.varint(3, 2);
        };
        let mut w = Writer::default();
        w.message(1, |state| {
            state.message(1, |a| {
                a.message(3, |l| l.varint(1, 615331));
                a.message(3, |l| l.varint(1, 168));
                a.string(5, "DEU");
            });
            state.message(5, |g| {
                g.varint_raw(9 << 3 | 5);
                g.0.extend_from_slice(&u32::from_be_bytes(*b"\0WoW").to_le_bytes());
                g.message(10, |l| l.varint(1, 1106089));
            });
            state.message(7, |r| {
                r.varint(3, 2);
                r.message(4, |h| handle(h, b"\0Pro"));
                r.message(4, |h| handle(h, b"\0WoW"));
            });
        });
        let p = Possessions::parse(&w.0).unwrap();
        assert_eq!(p.licenses, HashSet::from([615331, 168, 1106089]));
        assert_eq!(p.programs, HashSet::from([bgs::program_code("Pro"), bgs::program_code("WoW")]));
        // An empty answer must not read as an account without games.
        assert!(Possessions::parse(&[]).is_err());
    }

    use super::*;
    use crate::wire::reply as response;
    use tokio::io::{DuplexStream, duplex};

    #[test]
    fn a_friend_record_carries_its_note_and_the_day_it_began() {
        let record = |since: u64| {
            let mut w = Writer::default();
            w.varint(1, 7);
            w.varint(2, 1);
            w.string(3, "Tag#1");
            w.varint(6, since);
            // The service leaves the record's own note empty and keeps the note as an attribute.
            w.string(7, "");
            w.message(5, |a| {
                a.string(1, "friend_note");
                a.message(2, |v| v.string(4, "met in a raid"));
            });
            parse_friend(&Msg::parse(&w.0).unwrap()).unwrap()
        };
        let f = record(1_700_000_000);
        assert_eq!((f.since, f.note.as_deref()), (Some(1_700_000_000), Some("met in a raid")));
        assert_eq!(record(0).since, None, "zero is not a date");
        // A note in the record's own field still counts, and an empty one is no note.
        let mut w = Writer::default();
        w.varint(1, 7);
        w.string(3, "Tag#1");
        w.string(7, "plain");
        assert_eq!(parse_friend(&Msg::parse(&w.0).unwrap()).unwrap().note.as_deref(), Some("plain"));
        let mut w = Writer::default();
        w.varint(1, 7);
        w.string(3, "Tag#1");
        w.string(7, "");
        assert_eq!(parse_friend(&Msg::parse(&w.0).unwrap()).unwrap().note, None);
    }

    #[test]
    fn a_change_notification_keeps_what_only_the_list_carries() {
        let record = |fill: &dyn Fn(&mut Writer)| {
            let mut w = Writer::default();
            w.varint(1, 7);
            w.varint(2, 2);
            w.string(3, "Tag#1");
            fill(&mut w);
            Msg::parse(&w.0).unwrap()
        };
        let note_attr = |w: &mut Writer, text: &str| {
            w.message(5, |a| {
                a.string(1, "friend_note");
                a.message(2, |v| v.string(4, text));
            })
        };
        let listed = parse_friend(&record(&|w| {
            w.string(4, "Real Name");
            w.varint(6, 1_700_000_000);
            note_attr(w, "met in a raid");
        }))
        .unwrap();
        // The notification says nothing of them: all three stay.
        let bare = record(&|_| {});
        let kept = merged(Some(&listed), parse_friend(&bare).unwrap(), &bare);
        assert_eq!((kept.note.as_deref(), kept.since, kept.name.as_deref()), (Some("met in a raid"), Some(1_700_000_000), Some("Real Name")));
        // An empty note attribute is the note being removed; a new one replaces the old.
        let cleared = record(&|w| note_attr(w, ""));
        assert_eq!(merged(Some(&listed), parse_friend(&cleared).unwrap(), &cleared).note, None);
        let changed = record(&|w| note_attr(w, "new"));
        assert_eq!(merged(Some(&listed), parse_friend(&changed).unwrap(), &changed).note.as_deref(), Some("new"));
        // Someone not listed yet is taken as they come.
        assert_eq!(merged(None, parse_friend(&bare).unwrap(), &bare).note, None);
        // Favorites too: only a record that names the group can change it.
        let fav = Friend { favorite: true, ..listed.clone() };
        assert!(merged(Some(&fav), parse_friend(&bare).unwrap(), &bare).favorite);
        let left = record(&|w| {
            w.message(5, |a| {
                a.string(1, "group_membership");
                a.message(2, |v| v.varint(6, 0));
            })
        });
        assert!(!merged(Some(&fav), parse_friend(&left).unwrap(), &left).favorite);
    }

    #[test]
    fn the_shape_of_friend_records_names_fields_but_never_values() {
        let one = |note: Option<&str>| {
            let mut w = Writer::default();
            w.varint(1, 7);
            w.string(3, "Secret#1234");
            w.message(5, |a| {
                a.string(1, "group_membership");
                a.message(2, |v| v.varint(6, 1));
            });
            if let Some(n) = note {
                w.string(7, n);
            }
            Msg::parse(&w.0).unwrap()
        };
        let line = record_shape(&[one(None), one(Some("private words"))]);
        assert_eq!(line, "2 records; fields [1vx2 3bx2 5bx2 7bx1]; attributes [\"group_membership\"x2 value field {6}]");
        assert!(!line.contains("Secret") && !line.contains("private"));
    }

    const ME: u64 = 424242;
    const FRIEND: u64 = 1001;
    const OTHER: u64 = 1002;
    /// Becomes a friend during the session.
    const NEW: u64 = 1003;
    const TOKEN: &str = "EU-0123456789abcdef0123456789abcdef-424242";
    const NEXT_TOKEN: &str = "EU-00112233445566778899aabbccddeeff-424242";
    const LISTENER_AUTH: u32 = SVC_AUTH_LISTENER;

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

    fn creds() -> Credentials {
        Credentials { token: TOKEN.into(), region: "eu".into(), build: 1234, program: bgs::program_code("App"), platform: "Win".into(), locale: "enUS".into(), challenge: None, email: Some("me@example.com".into()), token_source: None }
    }

    fn friend(id: u64, tag: &str) -> Vec<u8> {
        let mut w = Writer::default();
        w.varint(1, id);
        w.varint(2, 1);
        w.string(3, tag);
        w.0
    }

    fn state_field(w: &mut Writer, title: u32, group: u32, field: u32, value: impl FnOnce(&mut Writer)) {
        w.message(3, |f| {
            f.message(1, |k| {
                k.varint(1, u64::from(title));
                k.varint(2, u64::from(group));
                k.varint(3, u64::from(field));
            });
            f.message(2, value);
        });
    }

    fn presence_push(entries: &[(u64, u64, Option<&str>)]) -> Vec<u8> {
        let avatars = |account| if account == FRIEND { Some(38u64) } else { None };
        let mut n = Writer::default();
        n.varint(1, ME);
        for &(account, state, activity) in entries {
            n.message(2, |s| {
                s.varint(1, account);
                state_field(s, TITLE_BN, 1, ACCOUNT_STATE, |v| v.varint(6, state));
                if let Some(av) = avatars(account) {
                    state_field(s, TITLE_BN, 1, ACCOUNT_AVATAR, |v| v.varint(6, av));
                }
                if account == FRIEND {
                    // The friend is in WoW and in the launcher: two game accounts.
                    for (unique, program) in [(7u64, "App"), (8, "WoW")] {
                        s.message(3, |f| {
                            f.message(1, |k| {
                                k.varint(1, u64::from(TITLE_BN));
                                k.varint(2, 2);
                                k.varint(3, u64::from(GAME_PROGRAM));
                                k.varint(4, unique);
                            });
                            f.message(2, |v| v.string(4, program));
                        });
                    }
                }
                if state == 0 {
                    state_field(s, TITLE_BN, 1, ACCOUNT_LAST_ONLINE, |v| v.varint(2, 1_700_000_000_000_000));
                }
                if let Some(a) = activity {
                    state_field(s, TITLE_BN, 1, ACCOUNT_ACTIVITY, |v| v.string(4, a));
                }
            });
        }
        frame(1, 0, Some(SVC_PRESENCE_LISTENER[0]), &n.0)
    }

    fn whisper_body(epoch: u64, position: u64, from: u64, to: u64, text: &str) -> Vec<u8> {
        let mut w = Writer::default();
        w.message(1, |i| {
            i.varint(1, epoch);
            i.varint(2, position);
        });
        w.varint(2, from);
        w.varint(3, to);
        w.string(5, text);
        w.0
    }

    /// Plays the service. `script` decides how the friends call is answered, so refusals can be tested.
    /// The first `chat_refusals` tries to open chat are denied.
    async fn server(mut s: DuplexStream, logon_status: u64, friends_subscribe_status: u64, mut chat_refusals: u32) {
        let Some((h, _)) = read_request(&mut s).await else { return };
        assert_eq!((h.method, h.hash), (1, None));
        let mut connected = Writer::default();
        connected.string(9, "instance-9");
        s.write_all(&response(0, 0, &connected.0)).await.unwrap();

        let Some((h, body)) = read_request(&mut s).await else { return };
        assert_eq!((h.method, h.hash), (1, Some(SVC_AUTHENTICATION)));
        let m = Msg::parse(&body).unwrap();
        assert_eq!(m.bytes(2).unwrap(), b"Win");
        let options = m.message(10).unwrap();
        assert_eq!(options.bytes(1).unwrap(), TOKEN.as_bytes());
        assert_eq!((options.bytes(10).unwrap(), options.bytes(12).unwrap()), (&b"me@example.com"[..], &b"BNET"[..]));
        assert!(!options.has(2) && !options.has(3), "the official client names no user agent or device here");
        s.write_all(&response(h.token, 0, &[])).await.unwrap();
        let mut res = Writer::default();
        if logon_status != 0 {
            res.varint(1, logon_status);
        } else {
            res.message(2, |r| {
                r.varint(1, ME);
                r.message(2, |g| {
                    g.varint(1, 77);
                    g.varint(2, u64::from(0x41_70_70u32));
                    g.varint(3, 2);
                });
                r.string(3, "Tester#1234");
                r.bytes(5, b"session-key");
                r.string(7, NEXT_TOKEN);
            });
        }
        s.write_all(&frame(1, 0, Some(LISTENER_AUTH), &res.0)).await.unwrap();
        if logon_status != 0 {
            return;
        }

        let (mut alive, mut echoed, mut listed) = (0, false, false);
        while let Some((h, body)) = read_request(&mut s).await {
            let ok = |b: &[u8]| response(h.token, 0, b);
            match (h.hash, h.method) {
                (None, 0) if h.is_response() => {
                    let m = Msg::parse(&body).unwrap();
                    assert_eq!((h.token, h.status, m.uint(1, None).unwrap(), m.bytes(2).unwrap()), (900, 0, 1234, &b"ping"[..]));
                    echoed = true;
                }
                (Some(SVC_SESSION), 1) => {
                    let m = Msg::parse(&body).unwrap();
                    assert_eq!(Msg::parse(m.bytes(1).unwrap()).unwrap().uint(1, None).unwrap(), 77, "creates the session for the account the logon named");
                    let mut r = Writer::default();
                    r.message(1, |i| i.string(3, "instance-9"));
                    r.message(2, |v| v.varint(2, 45));
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_FRIENDS), 1) => s.write_all(&response(h.token, friends_subscribe_status, &[])).await.unwrap(),
                (Some(SVC_FRIENDS), 5) => {
                    let mut r = Writer::default();
                    r.bytes(1, &friend(FRIEND, "Alice#1111"));
                    r.bytes(1, &friend(OTHER, "Bob#2222"));
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_FRIENDS), 4) => {
                    let mut r = Writer::default();
                    r.message(1, |i| {
                        i.varint(1, 5);
                        i.message(2, |u| u.string(2, "Carol#3333"));
                    });
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_FRIENDS), 3) => s.write_all(&ok(&[])).await.unwrap(),
                (Some(SVC_PRESENCE), 3) => {
                    let ids = Msg::parse(&body).unwrap().bytes(1).unwrap().to_vec();
                    let mut i = 0;
                    let mut got = vec![];
                    while i < ids.len() {
                        got.push(crate::wire::read_varint(&ids, &mut i).unwrap());
                    }
                    s.write_all(&ok(&[])).await.unwrap();
                    if std::mem::replace(&mut listed, true) {
                        assert_eq!(got, vec![NEW], "only someone new is asked for later");
                        s.write_all(&presence_push(&[(NEW, 1, None)])).await.unwrap();
                    } else {
                        assert_eq!(got, vec![ME, FRIEND, OTHER], "own account first, ids are sent packed");
                        s.write_all(&presence_push(&[(FRIEND, 1, Some("In App")), (OTHER, 0, None)])).await.unwrap();
                    }
                }
                (Some(SVC_FRIENDS), 9) => {
                    assert_eq!(Msg::parse(&body).unwrap().uint(1, None).unwrap(), 5);
                    s.write_all(&ok(&[])).await.unwrap();
                    let mut n = Writer::default();
                    n.bytes(2, &friend(NEW, "Carol#3333"));
                    s.write_all(&frame(1, 0, Some(SVC_FRIENDS_LISTENER[0]), &n.0)).await.unwrap();
                }
                (Some(SVC_FRIENDS), 13) => {
                    s.write_all(&ok(&[])).await.unwrap();
                    let mut n = Writer::default();
                    n.message(2, |a| a.varint(1, NEW));
                    s.write_all(&frame(2, 0, Some(SVC_FRIENDS_LISTENER[0]), &n.0)).await.unwrap();
                }
                (Some(SVC_WHISPER), 1) if chat_refusals > 0 => {
                    chat_refusals -= 1;
                    s.write_all(&response(h.token, 3, &[])).await.unwrap();
                }
                (Some(SVC_WHISPER), 1) => {
                    let mut r = Writer::default();
                    r.message(1, |v| {
                        v.varint(1, FRIEND);
                        v.message(2, |mk| {
                            mk.varint(1, 1_700_000_000_000_000);
                            mk.varint(2, 1_700_000_500_000_000);
                        });
                        v.string(3, "Alice#1111");
                    });
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_WHISPER), 4) => {
                    let m = Msg::parse(&body).unwrap();
                    assert_eq!(m.uint(1, None).unwrap(), FRIEND);
                    assert_eq!(m.message(2).unwrap().bytes(1).unwrap(), b"hello there");
                    let mut r = Writer::default();
                    r.bytes(1, &whisper_body(900, 1, ME, FRIEND, "hello there"));
                    s.write_all(&ok(&r.0)).await.unwrap();
                    // The friend answers.
                    let mut n = Writer::default();
                    n.varint(1, ME);
                    n.bytes(2, &whisper_body(950, 2, FRIEND, ME, "hi!"));
                    s.write_all(&frame(1, 0, Some(SVC_WHISPER_LISTENER[0]), &n.0)).await.unwrap();
                }
                (Some(SVC_WHISPER), 3) => {
                    let mut r = Writer::default();
                    r.bytes(1, &whisper_body(950, 2, FRIEND, ME, "second"));
                    r.bytes(1, &whisper_body(900, 1, ME, FRIEND, "first"));
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_FRIENDS), 8) => {
                    let m = Msg::parse(&body).unwrap();
                    if m.message(1).unwrap().has(10) {
                        assert_eq!((m.message(1).unwrap().uint(10, None).unwrap(), m.message(2).unwrap().uint(1, None).unwrap()), (FRIEND, 2), "a Real ID request to an account");
                    } else {
                        assert_eq!(m.message(1).unwrap().bytes(12).unwrap(), b"Dave#4444");
                    }
                    s.write_all(&ok(&[])).await.unwrap();
                }
                (Some(SVC_FRIENDS), 14) => {
                    let m = Msg::parse(&body).unwrap();
                    assert_eq!(m.uint(1, None).unwrap(), FRIEND);
                    let options = m.message(2).unwrap();
                    let attrs = options.messages(1).unwrap();
                    if attrs.iter().any(|a| a.opt_string(1).unwrap().as_deref() == Some("friend_note")) {
                        assert_eq!(attrs.len(), 1, "nothing else changes");
                        assert_eq!(attrs[0].message(2).unwrap().bytes(4).unwrap(), b"met in a raid", "the note is the attribute's text");
                        s.write_all(&ok(&[])).await.unwrap();
                        // The service then tells of the change in a bare record, with no note in it.
                        let mut n = Writer::default();
                        n.bytes(2, &friend(FRIEND, "Alice#1111"));
                        s.write_all(&frame(1, 0, Some(SVC_FRIENDS_LISTENER[0]), &n.0)).await.unwrap();
                        continue;
                    } else {
                        let seen: Vec<_> = attrs.iter().map(|a| (a.opt_string(1).unwrap().unwrap(), a.message(2).unwrap().uint(6, None).unwrap())).collect();
                        assert_eq!(seen, vec![("group_membership".to_string(), 1), ("GroupMembership".to_string(), 1)]);
                    }
                    s.write_all(&ok(&[])).await.unwrap();
                }
                (Some(SVC_PRESENCE), 6) => {
                    // A status flag (varint 1) or the avatar (uint, field 6) of the account's own presence.
                    let m = Msg::parse(&body).unwrap();
                    let u = &m.messages(1).unwrap()[0];
                    let key = u.message(1).unwrap();
                    assert_eq!((key.uint(1, None).unwrap(), key.uint(2, None).unwrap()), (u64::from(TITLE_BN), 1));
                    if key.uint(3, None).unwrap() == u64::from(ACCOUNT_AVATAR) {
                        assert_eq!(u.message(2).unwrap().uint(6, None).unwrap(), 225);
                    }
                    s.write_all(&ok(&[])).await.unwrap();
                }
                (Some(SVC_WHISPER), 7) => s.write_all(&ok(&[])).await.unwrap(),
                (Some(SVC_AUTHENTICATION), 3) => {
                    assert!(matches!(Msg::parse(&body).unwrap().uint(1, None).unwrap(), 5_730_135 | 4_288_624), "asks for a known game's login");
                    let mut r = Writer::default();
                    r.bytes(1, b"EU-fedcba9876543210fedcba9876543210-424242");
                    s.write_all(&ok(&r.0)).await.unwrap();
                }
                (Some(SVC_CONNECTION), 5) => {
                    alive += 1;
                    if alive == 2 {
                        let mut ask = Writer::default();
                        ask.fixed64(1, 1234);
                        ask.bytes(3, b"ping");
                        s.write_all(&frame(3, 900, Some(SVC_CONNECTION), &ask.0)).await.unwrap();
                    }
                    if alive == 6 {
                        assert!(echoed, "the echo is answered");
                        let mut bye = Writer::default();
                        bye.string(2, "maintenance");
                        s.write_all(&frame(4, 0, Some(SVC_CONNECTION), &bye.0)).await.unwrap();
                    }
                }
                other => panic!("unexpected request {other:?}"),
            }
        }
    }

    async fn collect_until(rx: &mut UnboundedReceiver<Event>, done: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut out = vec![];
        loop {
            let e = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("event in time").expect("channel open");
            let stop = done(&e);
            out.push(e);
            if stop {
                return out;
            }
        }
    }

    fn start(logon_status: u64, friends_status: u64) -> (UnboundedSender<Command>, UnboundedReceiver<Event>, tokio::task::JoinHandle<End>) {
        start_with(logon_status, friends_status, creds())
    }

    fn start_with(logon_status: u64, friends_status: u64, creds: Credentials) -> (UnboundedSender<Command>, UnboundedReceiver<Event>, tokio::task::JoinHandle<End>) {
        start_denied(logon_status, friends_status, 0, creds)
    }

    fn start_denied(logon_status: u64, friends_status: u64, chat_refusals: u32, creds: Credentials) -> (UnboundedSender<Command>, UnboundedReceiver<Event>, tokio::task::JoinHandle<End>) {
        let (client, srv) = duplex(1 << 20);
        tokio::spawn(server(srv, logon_status, friends_status, chat_refusals));
        let (ctx, mut crx) = unbounded_channel();
        let (etx, erx) = unbounded_channel();
        let h = tokio::spawn(async move {
            let emit = move |e: Event| {
                let _ = etx.send(e);
            };
            run(client, &creds, &mut crx, &emit).await
        });
        (ctx, erx, h)
    }

    #[tokio::test]
    async fn signs_in_and_loads_friends_presence_and_conversations() {
        let (_cmd, mut rx, _h) = start(0, 0);
        let events = collect_until(&mut rx, |e| matches!(e, Event::Presence { account, .. } if *account == OTHER)).await;
        assert!(matches!(&events[0], Event::Online { account: ME, battletag: Some(t) } if t == "Tester#1234"));
        let friends = events.iter().find_map(|e| if let Event::Friends(f) = e { Some(f.clone()) } else { None }).unwrap();
        assert_eq!(friends.iter().map(|f| (f.id, f.battletag.as_str())).collect::<Vec<_>>(), vec![(FRIEND, "Alice#1111"), (OTHER, "Bob#2222")]);
        assert!(events.iter().any(|e| matches!(e, Event::Received(i) if i.len() == 1 && i[0].name == "Carol#3333" && i[0].id == 5)));
        assert!(events.iter().any(|e| matches!(e, Event::Presence { account, status: Status::Online, activity: Some(a), avatar: Some(38), game: Some(g), .. } if *account == FRIEND && a == "In App" && g == "WoW")));
        assert!(events.iter().any(|e| matches!(e, Event::Presence { account, status: Status::Offline, activity: None, avatar: None, last_online: Some(1_700_000_000_000_000), game: None } if *account == OTHER)));
    }

    #[tokio::test(start_paused = true)]
    async fn denied_chat_is_asked_for_again_and_told_only_when_it_lasts() {
        for (refusals, logged, told) in [(2, 2, 0), (3, 2, 1), (5, 2, 1)] {
            let (_cmd, mut rx, _h) = start_denied(0, 0, refusals, creds());
            let (mut noted, mut failed) = (0, 0);
            loop {
                match tokio::time::timeout(Duration::from_secs(100), rx.recv()).await.expect("chat opens in the end").expect("channel open") {
                    Event::Failed(e) => {
                        assert_eq!(e, "opening chat failed (status 3)");
                        failed += 1;
                    }
                    Event::Diag(line) if line.starts_with("opening chat") => noted += 1,
                    Event::Conversations(_) => break,
                    _ => {}
                }
            }
            assert_eq!((noted, failed), (logged, told), "{refusals} refusals");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_connection_service_is_kept_awake_answered_and_heard() {
        let (_cmd, mut rx, h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Online { .. })).await;
        tokio::time::sleep(Duration::from_secs(160)).await;
        assert!(!h.is_finished(), "five keep-alives were taken");
        let end = tokio::time::timeout(Duration::from_secs(30), h).await.expect("the goodbye ends the session").unwrap();
        assert!(matches!(end, End::Lost(e) if e.to_string() == "the service closed the connection: maintenance"));
    }

    #[tokio::test]
    async fn sends_whispers_and_receives_replies_and_history_in_order() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Conversations(_))).await;
        cmd.send(Command::Send { to: FRIEND, text: "hello there".into() }).unwrap();
        let events = collect_until(&mut rx, |e| matches!(e, Event::Whisper(c) if c.from == FRIEND)).await;
        let Event::Whisper(mine) = &events[0] else { panic!("{events:?}") };
        assert_eq!((mine.peer, mine.from, mine.text.as_str(), mine.time_us), (FRIEND, ME, "hello there", 900));
        let Event::Whisper(theirs) = events.last().unwrap() else { unreachable!() };
        assert_eq!((theirs.peer, theirs.text.as_str()), (FRIEND, "hi!"));

        cmd.send(Command::History { peer: FRIEND }).unwrap();
        let events = collect_until(&mut rx, |e| matches!(e, Event::History { .. })).await;
        let Some(Event::History { peer, messages }) = events.last() else { unreachable!() };
        assert_eq!(*peer, FRIEND);
        assert_eq!(messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        assert!(messages[0].from == ME && messages[1].from == FRIEND);
    }

    #[tokio::test]
    async fn friend_requests_and_status_reach_the_service() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Conversations(_))).await;
        cmd.send(Command::AddFriend { battletag: "Dave#4444".into() }).unwrap();
        cmd.send(Command::SetStatus(Status::Busy)).unwrap();
        cmd.send(Command::Typing { peer: FRIEND, typing: true }).unwrap();
        // A request the server did not expect would panic its task and drop the connection.
        assert!(tokio::time::timeout(Duration::from_millis(300), async { while let Some(e) = rx.recv().await { assert!(!matches!(e, Event::Offline { .. } | Event::Failed(_)), "{e:?}") } }).await.is_err());
    }

    #[tokio::test]
    async fn the_status_of_a_friend_made_during_the_session_is_asked_for() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Conversations(_))).await;
        // Removed and added again, the friend must not stay offline either.
        for _ in 0..2 {
            cmd.send(Command::Accept { id: 5, level: 1 }).unwrap();
            let events = collect_until(&mut rx, |e| matches!(e, Event::Presence { account: NEW, .. })).await;
            assert!(events.iter().any(|e| matches!(e, Event::FriendAdded(f) if f.id == NEW)), "{events:?}");
            assert!(matches!(events.last(), Some(Event::Presence { status: Status::Online, .. })), "{events:?}");
            cmd.send(Command::Remove { account: NEW }).unwrap();
            collect_until(&mut rx, |e| matches!(e, Event::FriendRemoved(NEW))).await;
        }
    }

    #[tokio::test]
    async fn conversations_with_unread_messages_are_reported() {
        let (_cmd, mut rx, _h) = start(0, 0);
        let events = collect_until(&mut rx, |e| matches!(e, Event::Unread(_))).await;
        assert!(matches!(events.last(), Some(Event::Unread(u)) if *u == vec![(FRIEND, 1_700_000_000_000_000)]), "{events:?}");
    }

    #[tokio::test]
    async fn the_avatar_is_set_through_the_accounts_own_presence() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::LastMessages(_))).await;
        cmd.send(Command::SetAvatar { id: 225 }).unwrap();
        // The fake server asserts the field and value; a failed assertion drops the connection.
        assert!(tokio::time::timeout(Duration::from_millis(300), async { while let Some(e) = rx.recv().await { assert!(!matches!(e, Event::Offline { .. } | Event::Failed(_)), "{e:?}") } }).await.is_err());
    }

    #[tokio::test]
    async fn the_time_of_each_conversations_last_message_is_reported() {
        let (_cmd, mut rx, _h) = start(0, 0);
        let events = collect_until(&mut rx, |e| matches!(e, Event::LastMessages(_))).await;
        assert!(matches!(events.last(), Some(Event::LastMessages(l)) if *l == vec![(FRIEND, 1_700_000_500_000_000)]), "{events:?}");
    }

    #[tokio::test]
    async fn favorites_and_real_id_requests_go_to_the_service() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Unread(_))).await;
        cmd.send(Command::SetFavorite { id: FRIEND, on: true }).unwrap();
        let events = collect_until(&mut rx, |e| matches!(e, Event::FriendAdded(_))).await;
        assert!(matches!(events.last(), Some(Event::FriendAdded(f)) if f.id == FRIEND && f.favorite), "{events:?}");
        cmd.send(Command::SetNote { id: FRIEND, note: "met in a raid".into() }).unwrap();
        let events = collect_until(&mut rx, |e| matches!(e, Event::FriendAdded(_))).await;
        assert!(matches!(events.last(), Some(Event::FriendAdded(f)) if f.id == FRIEND && f.note.as_deref() == Some("met in a raid") && f.favorite), "{events:?}");
        let events = collect_until(&mut rx, |e| matches!(e, Event::FriendAdded(_))).await;
        assert!(matches!(events.last(), Some(Event::FriendAdded(f)) if f.id == FRIEND && f.note.as_deref() == Some("met in a raid") && f.favorite), "a bare notification must not wipe the note: {events:?}");
        cmd.send(Command::RealId { id: FRIEND }).unwrap();
        // The fake server asserts the request; a failed assertion drops the connection.
        assert!(tokio::time::timeout(Duration::from_millis(300), async { while let Some(e) = rx.recv().await { assert!(!matches!(e, Event::Offline { .. } | Event::Failed(_)), "{e:?}") } }).await.is_err());
    }

    #[tokio::test]
    async fn game_login_token_is_made_from_the_app_session_and_never_printed() {
        let (cmd, mut rx, _h) = start(0, 0);
        collect_until(&mut rx, |e| matches!(e, Event::Conversations(_))).await;
        cmd.send(Command::GameToken { title: 5_730_135 }).unwrap();
        let events = collect_until(&mut rx, |e| matches!(e, Event::GameToken { .. })).await;
        let Some(Event::GameToken { token: Ok(t), .. }) = events.last() else { panic!("{events:?}") };
        assert_eq!(t.expose(), "EU-fedcba9876543210fedcba9876543210-424242");
        assert!(!format!("{t:?}").contains("fedcba"));
    }

    #[test]
    fn a_logged_address_shows_no_values() {
        let url = "https://eu.account.battle.net/login/challenge/6094a278-1e17-457c-9665-e4cc0df991f9?app=App&ST=EU-1234";
        assert_eq!(url_shape(url), "https://eu.account.battle.net/login/challenge/<id> [app ST]");
        assert_eq!(url_shape("https://eu.account.battle.net/login/"), "https://eu.account.battle.net/login/ []");
    }

    #[tokio::test]
    async fn the_login_handed_out_at_the_sign_in_is_the_one_to_save() {
        let (_cmd, mut rx, _h) = start(0, 0);
        let events = collect_until(&mut rx, |e| matches!(e, Event::Conversations(_))).await;
        let saved: Vec<_> = events.iter().filter_map(|e| if let Event::SavedLogin(t) = e { Some(t.expose()) } else { None }).collect();
        assert_eq!(saved, [NEXT_TOKEN]);
        assert!(!events.iter().any(|e| matches!(e, Event::GameToken { .. })), "none is asked for");
    }

    #[tokio::test]
    async fn refused_logon_ends_without_retry() {
        let (_cmd, mut rx, h) = start(524, 0);
        let _ = rx.recv().await;
        assert!(matches!(h.await.unwrap(), End::Refused(r) if r.contains("524")));
    }

    #[tokio::test]
    async fn disabled_method_ends_without_retry() {
        let (_cmd, _rx, h) = start(0, METHOD_DISABLED);
        assert!(matches!(h.await.unwrap(), End::Refused(r) if r.contains("does not allow")));
    }

    #[test]
    fn presence_fields_become_a_status_and_activity() {
        let f = |field, value, deleted| Field { title: TITLE_BN, group: 1, field, unique: 0, value, deleted };
        let mut cur = PresenceState::default();
        apply_presence(&mut cur, &[f(ACCOUNT_STATE, Value::Uint(2), false), f(ACCOUNT_ACTIVITY, Value::Text("In App".into()), false)]);
        assert_eq!((cur.status, cur.activity.as_deref()), (Status::Away, Some("In App")));
        apply_presence(&mut cur, &[f(ACCOUNT_STATE, Value::Uint(3), false), f(ACCOUNT_AVATAR, Value::Uint(225), false)]);
        assert_eq!((cur.status, cur.avatar), (Status::Busy, Some(225)));
        apply_presence(&mut cur, &[f(ACCOUNT_AVATAR, Value::Uint(0), false)]);
        assert_eq!(cur.avatar, None, "0 means no avatar");
        apply_presence(&mut cur, &[f(ACCOUNT_ACTIVITY, Value::None, true)]);
        assert_eq!((cur.status, cur.activity.as_deref()), (Status::Busy, None));
        apply_presence(&mut cur, &[f(ACCOUNT_STATE, Value::Uint(1), false), f(ACCOUNT_ACTIVITY, Value::Text("x".into()), false)]);
        // An empty online-game-accounts list wins over a stale state: the account went offline.
        apply_presence(&mut cur, &[f(ACCOUNT_ONLINE_GAMES, Value::Blob(vec![]), false)]);
        assert_eq!((cur.status, cur.activity.as_deref()), (Status::Offline, None));
        // Programs come per game account; the launcher alone is not a game, and a deleted entry is gone.
        let prog = |unique, text: &str, deleted| Field { title: TITLE_BN, group: 2, field: GAME_PROGRAM, unique, value: Value::Text(text.into()), deleted };
        let mut g = PresenceState::default();
        apply_presence(&mut g, &[prog(1, "App", false)]);
        assert_eq!(g.game(), None);
        apply_presence(&mut g, &[prog(3, "BNET", false), prog(4, "B", false)]);
        assert_eq!(g.game(), None, "other Battle.net clients are not games");
        apply_presence(&mut g, &[prog(3, "BNET", true), prog(4, "B", true)]);
        apply_presence(&mut g, &[prog(2, "D3", false)]);
        assert_eq!(g.game().as_deref(), Some("D3"));
        apply_presence(&mut g, &[prog(2, "D3", true)]);
        assert_eq!(g.game(), None);
        apply_presence(&mut g, &[prog(2, "WoW", false), f(ACCOUNT_ONLINE_GAMES, Value::Blob(vec![]), false)]);
        assert!(g.programs.is_empty(), "offline clears them");
        // The account's own list of online game accounts names the game too, with or without per game account fields.
        let account = |title: u64| {
            let mut handle = Writer::default();
            handle.varint(1, 7);
            handle.varint(2, title);
            handle.varint(3, 2);
            let mut online = Writer::default();
            online.bytes(1, &handle.0);
            let mut w = Writer::default();
            w.bytes(1, &online.0);
            w.0
        };
        let mut g = PresenceState::default();
        apply_presence(&mut g, &[f(ACCOUNT_ONLINE_GAMES, Value::Blob([account(0x417070), account(0x576F57)].concat()), false)]);
        assert_eq!(g.online_programs, ["App", "WoW"]);
        assert_eq!(g.game().as_deref(), Some("WoW"));
        apply_presence(&mut g, &[f(ACCOUNT_ONLINE_GAMES, Value::Blob(account(0x417070)), false)]);
        assert_eq!(g.game(), None, "only the launcher is left");
        apply_presence(&mut g, &[f(ACCOUNT_ONLINE_GAMES, Value::Blob(vec![]), false)]);
        assert!(g.online_programs.is_empty());
        // Other titles' fields are not the account's presence.
        let other = Field { title: 5_730_135, group: 1, field: ACCOUNT_STATE, unique: 0, value: Value::Uint(1), deleted: false };
        apply_presence(&mut cur, &[other]);
        assert_eq!(cur.status, Status::Offline);
    }
}
