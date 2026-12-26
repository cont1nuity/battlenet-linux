//! What the friends panel shows: the social connection's events folded into state the window can render.
use bnet_core::social::{Chat, Command, Event, Friend, Invite, Status};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long a dropped connection may take to come back before the panel shows it as gone.
const SHORT_BREAK: Duration = Duration::from_secs(20);

pub(crate) enum Link {
    Off,
    Connecting,
    /// A login window is open for the service's security check.
    Verifying,
    Online,
    Offline { reason: String, retrying: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    Header,
    Friend,
    Received,
    Sent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) kind: RowKind,
    pub(crate) id: u64,
    pub(crate) name: String,
    /// The whole BattleTag (or Real ID name), for the hover tip; the list itself shows the short name.
    pub(crate) tag: String,
    pub(crate) sub: String,
    pub(crate) status: Status,
    pub(crate) unread: u32,
    pub(crate) favorite: bool,
    pub(crate) real_id: bool,
    /// A friend, so the friend options apply.
    pub(crate) friend: bool,
    pub(crate) avatar: Option<u32>,
    pub(crate) game: Option<String>,
    /// The note kept on a friend, and how long they have been one ("Friends for 2 years"), with the day it began.
    pub(crate) note: String,
    pub(crate) since: String,
    pub(crate) since_date: String,
    /// On a header: its key, for folding the group.
    pub(crate) key: &'static str,
    pub(crate) expanded: bool,
}

/// What is known of a friend's presence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Pres {
    pub(crate) status: Status,
    pub(crate) activity: Option<String>,
    pub(crate) avatar: Option<u32>,
    pub(crate) last_online: Option<u64>,
    /// Program code of the game being played.
    pub(crate) game: Option<String>,
}

pub(crate) struct Chats {
    pub(crate) link: Link,
    /// When the connection dropped, while it is a short break: the panel then goes on showing what it did.
    pub(crate) lost_at: Option<Instant>,
    pub(crate) me: Option<String>,
    pub(crate) own_id: u64,
    pub(crate) friends: Vec<Friend>,
    presence: HashMap<u64, Pres>,
    pub(crate) own_avatar: Option<u32>,
    /// When each conversation last had a message, in microseconds.
    last_message: HashMap<u64, u64>,
    /// Groups of the friends list folded shut.
    pub(crate) collapsed: HashSet<&'static str>,
    /// The Chats and Groups window is open.
    pub(crate) show_chats: bool,
    pub(crate) received: Vec<Invite>,
    pub(crate) sent: Vec<Invite>,
    /// Names of people we have talked to, friends or not.
    peers: HashMap<u64, String>,
    msgs: HashMap<u64, Vec<Chat>>,
    history_asked: HashSet<u64>,
    unread: HashMap<u64, u32>,
    /// Per conversation, the time the account last read it, for counting messages that came in while it was away.
    last_read: HashMap<u64, u64>,
    pub(crate) open: Option<u64>,
    /// The conversation shown in the Chats and Groups window.
    pub(crate) popout: Option<u64>,
    typing: HashSet<u64>,
    pub(crate) status: Status,
    /// Set by anything that changes what is on screen.
    pub(crate) dirty: bool,
}

impl Default for Chats {
    fn default() -> Self {
        Self {
            link: Link::Off,
            lost_at: None,
            me: None,
            own_id: 0,
            friends: vec![],
            presence: HashMap::new(),
            own_avatar: None,
            last_message: HashMap::new(),
            collapsed: HashSet::new(),
            show_chats: false,
            received: vec![],
            sent: vec![],
            peers: HashMap::new(),
            msgs: HashMap::new(),
            history_asked: HashSet::new(),
            unread: HashMap::new(),
            last_read: HashMap::new(),
            open: None,
            popout: None,
            typing: HashSet::new(),
            status: Status::Online,
            dirty: true,
        }
    }
}

impl Chats {
    /// Folds an event in; returns requests the service should get in answer.
    pub(crate) fn apply(&mut self, e: Event) -> Vec<Command> {
        self.dirty = true;
        let mut out = vec![];
        match e {
            Event::Online { account, battletag } => {
                self.link = Link::Online;
                self.lost_at = None;
                self.own_id = account;
                self.me = battletag;
            }
            Event::Friends(f) => self.friends = f,
            Event::FriendAdded(f) => {
                self.friends.retain(|x| x.id != f.id);
                self.friends.push(f);
            }
            Event::FriendRemoved(id) => {
                self.friends.retain(|x| x.id != id);
                self.presence.remove(&id);
                if self.open == Some(id) {
                    self.open = None;
                }
                if self.popout == Some(id) {
                    self.popout = None;
                }
            }
            Event::Received(v) => self.received = v,
            Event::Sent(v) => self.sent = v,
            Event::ReceivedAdded(i) => {
                self.received.retain(|x| x.id != i.id);
                self.received.push(i);
            }
            Event::ReceivedRemoved(id) => self.received.retain(|x| x.id != id),
            Event::SentAdded(i) => {
                self.sent.retain(|x| x.id != i.id);
                self.sent.push(i);
            }
            Event::SentRemoved(id) => self.sent.retain(|x| x.id != id),
            Event::Presence { account, status, activity, avatar, last_online, game } => {
                if account == self.own_id {
                    self.own_avatar = avatar;
                }
                self.presence.insert(account, Pres { status, activity, avatar, last_online, game });
            }
            Event::LastMessages(list) => self.last_message.extend(list),
            Event::Unread(list) => {
                for (peer, read) in list {
                    if self.is_open(peer) {
                        continue;
                    }
                    self.last_read.insert(peer, micros(read));
                    // The messages themselves come with the history.
                    if self.history_asked.insert(peer) {
                        out.push(Command::History { peer });
                    } else {
                        self.recount(peer);
                    }
                }
            }
            Event::Conversations(c) => {
                for (id, tag) in c {
                    if !tag.is_empty() {
                        self.peers.insert(id, tag);
                    }
                }
            }
            Event::Whisper(m) => {
                let peer = m.peer;
                self.insert(m.clone());
                if m.from != self.own_id {
                    if self.is_open(peer) {
                        out.push(Command::MarkRead { peer });
                    } else {
                        *self.unread.entry(peer).or_default() += 1;
                    }
                    self.typing.remove(&peer);
                }
            }
            Event::History { peer, messages } => {
                for m in messages {
                    self.insert(m);
                }
                self.history_asked.insert(peer);
                self.recount(peer);
            }
            Event::Typing { peer, typing } => {
                if typing {
                    self.typing.insert(peer);
                } else {
                    self.typing.remove(&peer);
                }
            }
            Event::Verifying => self.link = Link::Verifying,
            Event::Failed(_) | Event::Diag(_) | Event::SavedLogin(_) | Event::GameToken { .. } | Event::AccountStatus { .. } | Event::Possessions(_) => self.dirty = false,
            Event::Offline { reason, retrying } => {
                if !retrying {
                    self.lost_at = None;
                } else if matches!(self.link, Link::Online) {
                    self.lost_at = Some(Instant::now());
                }
                self.link = Link::Offline { reason, retrying };
                if self.lost_at.is_none() {
                    self.presence.clear();
                }
                self.typing.clear();
                self.history_asked.clear();
            }
        }
        out
    }

    /// Shows the connection as gone once the break is no longer a short one.
    pub(crate) fn end_break(&mut self, now: Instant) {
        if self.lost_at.is_some_and(|t| now >= t + SHORT_BREAK) {
            self.lost_at = None;
            self.presence.clear();
            self.dirty = true;
        }
    }

    /// Keeps a conversation ordered by time and ignores a message already shown (a reply and its echo).
    fn insert(&mut self, m: Chat) {
        let list = self.msgs.entry(m.peer).or_default();
        let key = (m.time_us, m.position);
        match list.binary_search_by_key(&key, |x| (x.time_us, x.position)) {
            Ok(_) => {}
            Err(i) => list.insert(i, m),
        }
    }

    /// Messages from the peer newer than the time the account last read them.
    fn recount(&mut self, peer: u64) {
        let Some(read) = self.last_read.get(&peer).copied() else { return };
        let n = self.msgs.get(&peer).map_or(0, |l| l.iter().filter(|m| m.from != self.own_id && m.time_us > read).count());
        if n > 0 && !self.is_open(peer) {
            self.unread.insert(peer, n as u32);
        } else {
            self.unread.remove(&peer);
        }
    }

    pub(crate) fn name(&self, id: u64) -> String {
        self.friends
            .iter()
            .find(|f| f.id == id)
            .map(|f| label(f, &base_counts(&self.friends)))
            .or_else(|| self.peers.get(&id).cloned())
            .or_else(|| self.received.iter().find(|i| i.id == id).map(|i| i.name.clone()))
            .unwrap_or_else(|| format!("Account {id}"))
    }

    pub(crate) fn status_of(&self, id: u64) -> Status {
        self.presence.get(&id).map(|p| p.status).unwrap_or_default()
    }

    pub(crate) fn activity_of(&self, id: u64) -> Option<&str> {
        self.presence.get(&id).and_then(|p| p.activity.as_deref())
    }

    /// A line for the chat log on what the presence data held, to see at a glance whether avatars and times arrive.
    pub(crate) fn summary(&self, now_us: u64) -> String {
        let friends = self.friends.len();
        let with_avatar = self.friends.iter().filter(|f| self.presence.get(&f.id).is_some_and(|p| p.avatar.is_some())).count();
        let in_game = self.presence.values().filter(|p| p.game.is_some()).count();
        let (with_note, with_since) = (self.friends.iter().filter(|f| f.note.is_some()).count(), self.friends.iter().filter(|f| f.since.is_some()).count());
        let mut games: std::collections::BTreeMap<&str, u32> = Default::default();
        for g in self.presence.values().filter_map(|p| p.game.as_deref()) {
            *games.entry(g).or_default() += 1;
        }
        let offline: Vec<&Pres> = self.friends.iter().filter_map(|f| self.presence.get(&f.id)).filter(|p| p.status == Status::Offline).collect();
        let ages: Vec<u64> = offline.iter().filter_map(|p| p.last_online).filter_map(|t| now_us.checked_sub(t)).map(|d| d / 3_600_000_000).collect();
        format!(
            "presence: own avatar {:?}; {with_avatar}/{friends} friends with an avatar; {in_game} in a game {games:?}; {with_note} with a note, {with_since} with a start date; {} offline, {} with a last-online time ({}..{} hours ago)",
            self.own_avatar,
            offline.len(),
            ages.len(),
            ages.iter().min().copied().unwrap_or(0),
            ages.iter().max().copied().unwrap_or(0)
        )
    }

    /// Every avatar id in use, own first.
    pub(crate) fn avatar_ids(&self) -> Vec<u32> {
        self.own_avatar.into_iter().chain(self.presence.values().filter_map(|p| p.avatar)).collect()
    }

    pub(crate) fn friend(&self, id: u64) -> Option<&Friend> {
        self.friends.iter().find(|f| f.id == id)
    }

    pub(crate) fn avatar_of(&self, id: u64) -> Option<u32> {
        self.presence.get(&id).and_then(|p| p.avatar)
    }

    pub(crate) fn is_typing(&self, id: u64) -> bool {
        self.typing.contains(&id)
    }

    pub(crate) fn messages(&self, peer: u64) -> &[Chat] {
        self.msgs.get(&peer).map(Vec::as_slice).unwrap_or(&[])
    }

    pub(crate) fn unread_total(&self) -> u32 {
        self.unread.values().sum()
    }

    /// Whether a conversation is on screen, in the friends panel or in the Chats and Groups window.
    pub(crate) fn is_open(&self, peer: u64) -> bool {
        self.open == Some(peer) || (self.show_chats && self.popout == Some(peer))
    }

    /// Opens a conversation: asks for its history once and tells the service it was read.
    pub(crate) fn open_chat(&mut self, peer: u64) -> Vec<Command> {
        self.open = Some(peer);
        self.mark_open(peer)
    }

    /// Same, in the Chats and Groups window.
    pub(crate) fn open_popout(&mut self, peer: u64) -> Vec<Command> {
        self.popout = Some(peer);
        self.mark_open(peer)
    }

    fn mark_open(&mut self, peer: u64) -> Vec<Command> {
        self.unread.remove(&peer);
        self.last_read.remove(&peer);
        self.dirty = true;
        let mut out = vec![Command::MarkRead { peer }];
        if self.history_asked.insert(peer) {
            out.push(Command::History { peer });
        }
        out
    }

    pub(crate) fn close_chat(&mut self) {
        self.open = None;
        self.dirty = true;
    }

    /// The list as shown: friends with new messages first, then requests, favorites and the other friends, each in
    /// groups that can be folded. In each group friends in a game come first, then those in the app, then offline ones, each by name.
    pub(crate) fn rows(&self, filter: &str, now_us: u64) -> Vec<Row> {
        let needle = filter.trim().to_lowercase();
        let keep = |name: &str| needle.is_empty() || name.to_lowercase().contains(&needle);
        let mut rows = vec![];
        let fold = |rows: &mut Vec<Row>, key: &'static str, text: String, members: Vec<Row>| {
            let open = !self.collapsed.contains(key);
            rows.push(header(key, text, open));
            if open {
                rows.extend(members);
            }
        };

        let counts = base_counts(&self.friends);
        let mut unread_rows = vec![];
        let (mut favorites, mut others) = (vec![], vec![]);
        let (mut fav_online, mut other_online) = (0, 0);
        for f in self.friends.iter().filter(|f| keep(f.display())) {
            let p = self.presence.get(&f.id).cloned().unwrap_or_default();
            let unread = self.unread.get(&f.id).copied().unwrap_or(0);
            let sub = if self.typing.contains(&f.id) {
                "typing...".to_string()
            } else {
                match (p.status, p.activity) {
                    (Status::Offline, _) => p.last_online.and_then(|t| offline_for(now_us, t)).map_or_else(|| "Offline".to_string(), |d| format!("Offline for {d}")),
                    (_, Some(a)) => a,
                    (Status::Away, None) => "Away".into(),
                    (Status::Busy, None) => "Busy".into(),
                    (Status::Online, None) => "Online".into(),
                }
            };
            let (since, since_date) = f.since.and_then(|t| friendship(now_us, t)).unwrap_or_default();
            let row = Row { kind: RowKind::Friend, id: f.id, name: label(f, &counts), tag: f.battletag.clone(), sub, status: p.status, unread, favorite: f.favorite, real_id: f.real_id, friend: true, avatar: p.avatar, game: p.game.clone(), note: f.note.clone().unwrap_or_default(), since, since_date, key: "", expanded: false };
            let online = p.status != Status::Offline;
            if f.favorite {
                fav_online += u32::from(online);
            } else {
                other_online += u32::from(online);
            }
            if unread > 0 {
                unread_rows.push(row);
            } else if f.favorite {
                favorites.push(row);
            } else {
                others.push(row);
            }
        }
        let (fav_total, other_total) = (favorites.len() as u32 + unread_rows.iter().filter(|r| r.favorite).count() as u32, others.len() as u32 + unread_rows.iter().filter(|r| !r.favorite).count() as u32);
        // Friends in a game first, then those only in the launcher (away or busy included), then the offline ones.
        let rank = |r: &Row| match (r.status, &r.game) {
            (Status::Offline, _) => 2,
            (_, Some(_)) => 0,
            _ => 1,
        };
        let order = |a: &Row, b: &Row| rank(a).cmp(&rank(b)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        unread_rows.sort_by(order);
        favorites.sort_by(order);
        others.sort_by(order);

        if !unread_rows.is_empty() {
            fold(&mut rows, "new", format!("New messages - {}", unread_rows.len()), unread_rows);
        }
        let requests: Vec<Row> = self
            .received
            .iter()
            .filter(|i| keep(&i.name))
            .map(|i| request_row(RowKind::Received, i, "wants to be your friend"))
            .chain(self.sent.iter().filter(|i| keep(&i.name)).map(|i| request_row(RowKind::Sent, i, "request sent")))
            .collect();
        if !requests.is_empty() {
            fold(&mut rows, "requests", format!("Friend requests - {}", requests.len()), requests);
        }
        if fav_total > 0 {
            fold(&mut rows, "favorites", format!("Favorites - {fav_online}/{fav_total}"), favorites);
        }
        if other_total > 0 {
            fold(&mut rows, "friends", format!("Friends - {other_online}/{other_total}"), others);
        }
        rows
    }

    /// Conversations, newest first: everyone with whom there was a message, friend or not.
    pub(crate) fn conversations(&self, filter: &str, now_us: u64) -> Vec<Row> {
        let needle = filter.trim().to_lowercase();
        let counts = base_counts(&self.friends);
        let mut peers: HashSet<u64> = self.last_message.keys().copied().collect();
        peers.extend(self.msgs.iter().filter(|(_, l)| !l.is_empty()).map(|(p, _)| *p));
        let mut list: Vec<(u64, Row)> = peers
            .into_iter()
            .filter_map(|id| {
                let friend = self.friends.iter().find(|f| f.id == id);
                let name = friend.map_or_else(|| self.name(id), |f| label(f, &counts));
                if !needle.is_empty() && !name.to_lowercase().contains(&needle) {
                    return None;
                }
                let newest = self.msgs.get(&id).and_then(|l| l.last());
                let when = self.last_message.get(&id).copied().into_iter().chain(newest.map(|m| m.time_us)).max().unwrap_or(0);
                let p = self.presence.get(&id).cloned().unwrap_or_default();
                let sub = match newest {
                    Some(m) => format!("{}{}", if m.from == self.own_id { "You: " } else { "" }, m.text.lines().next().unwrap_or("")),
                    None => ago(now_us, when).map_or(String::new(), |d| format!("{d} ago")),
                };
                let tag = friend.map_or_else(|| name.clone(), |f| f.battletag.clone());
                let row = Row { kind: RowKind::Friend, id, name, tag, sub, status: p.status, unread: self.unread.get(&id).copied().unwrap_or(0), favorite: friend.is_some_and(|f| f.favorite), real_id: friend.is_some_and(|f| f.real_id), friend: friend.is_some(), avatar: p.avatar, game: p.game.clone(), note: friend.and_then(|f| f.note.clone()).unwrap_or_default(), since: String::new(), since_date: String::new(), key: "", expanded: false };
                Some((when, row))
            })
            .collect();
        list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
        list.into_iter().take(200).map(|(_, r)| r).collect()
    }
}

fn request_row(kind: RowKind, i: &Invite, sub: &str) -> Row {
    Row { kind, id: i.id, name: i.name.clone(), tag: i.name.clone(), sub: sub.into(), status: Status::Offline, unread: 0, favorite: false, real_id: false, friend: false, avatar: None, game: None, note: String::new(), since: String::new(), since_date: String::new(), key: "", expanded: false }
}

/// "3 hours", "9 days": how long ago a time in microseconds was, in the largest unit that fits; `None` for the future.
fn ago(now_us: u64, then_us: u64) -> Option<String> {
    let secs = now_us.checked_sub(then_us)? / 1_000_000;
    let (n, unit) = match secs {
        0..=59 => (1, "minute"),
        60..=3599 => (secs / 60, "minute"),
        3600..=86_399 => (secs / 3600, "hour"),
        86_400..=2_591_999 => (secs / 86_400, "day"),
        2_592_000..=31_535_999 => (secs / 2_592_000, "month"),
        _ => (secs / 31_536_000, "year"),
    };
    Some(format!("{n} {unit}{}", if n == 1 { "" } else { "s" }))
}

/// How long a friendship has lasted ("Friends for 2 years and 3 months") and the day it began ("Since 12.03.2024"); `None`
/// for a start that cannot be right.
fn friendship(now_us: u64, since_s: u64) -> Option<(String, String)> {
    use chrono::Local;
    let days = (now_us / 1_000_000).checked_sub(since_s)? / 86_400;
    let plural = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    let span = match days {
        0 => "less than a day".to_string(),
        1..=29 => plural(days, "day"),
        30..=364 => plural(days / 30, "month"),
        _ => match (days % 365 / 30).min(11) {
            0 => plural(days / 365, "year"),
            m => format!("{} and {}", plural(days / 365, "year"), plural(m, "month")),
        },
    };
    let date = chrono::DateTime::from_timestamp(i64::try_from(since_s).ok()?, 0)?.with_timezone(&Local).format("%d.%m.%Y");
    Some((format!("Friends for {span}"), format!("Since {date}")))
}

/// Same, but nothing for a time that cannot be right (zero or far in the past).
fn offline_for(now_us: u64, then_us: u64) -> Option<String> {
    if then_us <= 946_684_800_000_000 {
        return None;
    }
    // Under a minute says so instead of rounding up to "1 minute".
    if now_us.checked_sub(then_us)? < 60_000_000 {
        return Some("<1 minute".into());
    }
    ago(now_us, then_us)
}

/// Message times may come in seconds, milliseconds or microseconds; the conversation uses microseconds.
fn micros(t: u64) -> u64 {
    if t < 100_000_000_000 {
        t * 1_000_000
    } else if t < 100_000_000_000_000 {
        t * 1_000
    } else {
        t
    }
}

/// How many friends share each name once the `#number` is dropped.
fn base_counts(friends: &[Friend]) -> HashMap<String, u32> {
    let mut m = HashMap::new();
    for f in friends {
        *m.entry(base_name(f.display()).to_lowercase()).or_default() += 1;
    }
    m
}

pub(crate) fn base_name(full: &str) -> &str {
    full.split('#').next().unwrap_or(full)
}

/// The name shown for a friend: no `#number` unless another friend has the same name.
fn label(f: &Friend, counts: &HashMap<String, u32>) -> String {
    let full = f.display();
    let base = base_name(full);
    if counts.get(&base.to_lowercase()).copied().unwrap_or(0) > 1 { full.to_string() } else { base.to_string() }
}

fn header(key: &'static str, text: String, expanded: bool) -> Row {
    Row { kind: RowKind::Header, id: 0, name: text, tag: String::new(), sub: String::new(), status: Status::Offline, unread: 0, favorite: false, real_id: false, friend: false, avatar: None, game: None, note: String::new(), since: String::new(), since_date: String::new(), key, expanded }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn favorite(id: u64, tag: &str) -> Friend {
        Friend { favorite: true, ..friend(id, tag) }
    }

    fn friend(id: u64, tag: &str) -> Friend {
        Friend { id, battletag: tag.into(), name: None, note: None, since: None, favorite: false, real_id: false }
    }

    fn chat(peer: u64, from: u64, text: &str, t: u64, pos: u64) -> Chat {
        Chat { peer, from, text: text.into(), time_us: t, position: pos }
    }

    const NOW: u64 = 1_800_000_000_000_000;

    fn loaded() -> Chats {
        let mut c = Chats { own_id: 1, ..Default::default() };
        c.apply(Event::Friends(vec![friend(10, "zed#1"), friend(11, "Amy#2"), friend(12, "bob#3")]));
        c.apply(Event::Presence { account: 11, status: Status::Online, activity: Some("In App".into()), avatar: None, last_online: None, game: None });
        c.apply(Event::Presence { account: 12, status: Status::Away, activity: None, avatar: None, last_online: None, game: None });
        c
    }

    #[test]
    fn favorites_form_their_own_group_above_the_other_friends() {
        let mut c = loaded();
        c.apply(Event::FriendAdded(favorite(10, "zed#1")));
        c.apply(Event::FriendAdded(favorite(12, "bob#3")));
        let rows = c.rows("", NOW);
        let names: Vec<_> = rows.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(
            names,
            [(RowKind::Header, "Favorites - 1/2"), (RowKind::Friend, "bob"), (RowKind::Friend, "zed"), (RowKind::Header, "Friends - 1/1"), (RowKind::Friend, "Amy")],
            "the count is online of all; an away favorite comes before an offline one"
        );
    }

    #[test]
    fn a_folded_group_keeps_its_header_and_count_but_hides_its_friends() {
        let mut c = loaded();
        c.collapsed.insert("friends");
        let rows = c.rows("", NOW);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].name.as_str(), rows[0].key, rows[0].expanded), ("Friends - 2/3", "friends", false));
    }

    #[test]
    fn friends_in_a_game_come_first_then_those_in_the_app_then_offline_ones() {
        let mut c = loaded();
        c.apply(Event::FriendAdded(friend(13, "Dan#4")));
        c.apply(Event::FriendAdded(friend(14, "Eve#5")));
        // bob is away in the app, Amy in the app, Dan and zed play, Eve is offline.
        c.apply(Event::Presence { account: 13, status: Status::Busy, activity: Some("Raid".into()), avatar: None, last_online: None, game: Some("WoW".into()) });
        c.apply(Event::Presence { account: 10, status: Status::Online, activity: None, avatar: None, last_online: None, game: Some("D3".into()) });
        let rows = c.rows("", NOW);
        let order: Vec<_> = rows.iter().filter(|r| r.kind == RowKind::Friend).map(|r| (r.name.as_str(), r.game.as_deref())).collect();
        assert_eq!(order, [("Dan", Some("WoW")), ("zed", Some("D3")), ("Amy", None), ("bob", None), ("Eve", None)]);
    }

    #[test]
    fn offline_friends_say_for_how_long() {
        let mut c = loaded();
        let hours_ago = |h: u64| NOW - h * 3_600_000_000;
        c.apply(Event::Presence { account: 10, status: Status::Offline, activity: None, avatar: Some(38), last_online: Some(hours_ago(3)), game: None });
        let zed = c.rows("", NOW).into_iter().find(|r| r.id == 10).unwrap();
        assert_eq!((zed.sub.as_str(), zed.avatar), ("Offline for 3 hours", Some(38)));
        c.apply(Event::Presence { account: 10, status: Status::Offline, activity: None, avatar: None, last_online: Some(NOW - 9 * 86_400_000_000), game: None });
        assert_eq!(c.rows("", NOW).into_iter().find(|r| r.id == 10).unwrap().sub, "Offline for 9 days");
        c.apply(Event::Presence { account: 10, status: Status::Offline, activity: None, avatar: None, last_online: Some(NOW - 60_000_000), game: None });
        assert_eq!(c.rows("", NOW).into_iter().find(|r| r.id == 10).unwrap().sub, "Offline for 1 minute");
        c.apply(Event::Presence { account: 10, status: Status::Offline, activity: None, avatar: None, last_online: Some(NOW - 59_000_000), game: None });
        assert_eq!(c.rows("", NOW).into_iter().find(|r| r.id == 10).unwrap().sub, "Offline for <1 minute");
        c.apply(Event::Presence { account: 10, status: Status::Offline, activity: None, avatar: None, last_online: Some(0), game: None });
        assert_eq!(c.rows("", NOW).into_iter().find(|r| r.id == 10).unwrap().sub, "Offline", "a time that cannot be right is not shown");
    }

    #[test]
    fn conversations_list_newest_first_with_the_last_message() {
        let mut c = loaded();
        c.apply(Event::Conversations(vec![(10, "zed#1".into()), (77, "Stranger#5".into())]));
        c.apply(Event::LastMessages(vec![(10, NOW - 7_200_000_000), (77, NOW - 86_400_000_000), (11, NOW - 60_000_000)]));
        c.apply(Event::History { peer: 11, messages: vec![chat(11, 1, "see you", NOW - 60_000_000, 1)] });
        let list = c.conversations("", NOW);
        assert_eq!(list.iter().map(|r| (r.name.as_str(), r.sub.as_str())).collect::<Vec<_>>(), [("Amy", "You: see you"), ("zed", "2 hours ago"), ("Stranger#5", "1 day ago")]);
        assert_eq!(c.conversations("str", NOW).len(), 1);
    }

    #[test]
    fn the_number_is_shown_only_for_friends_with_the_same_name() {
        let mut c = loaded();
        c.apply(Event::FriendAdded(friend(20, "Amy#7")));
        let names: Vec<_> = c.rows("", NOW).into_iter().filter(|r| r.kind == RowKind::Friend).map(|r| r.name).collect();
        assert!(names.contains(&"Amy#2".to_string()) && names.contains(&"Amy#7".to_string()) && names.contains(&"bob".to_string()), "{names:?}");
        assert_eq!(c.name(20), "Amy#7");
        assert_eq!(c.name(12), "bob");
    }

    #[test]
    fn messages_that_came_in_while_offline_count_as_unread() {
        let mut c = Chats { own_id: 1, ..loaded() };
        let asked = c.apply(Event::Unread(vec![(10, 100_000_000_000_000)]));
        assert!(matches!(asked[..], [Command::History { peer: 10 }]), "history is fetched to count them");
        c.apply(Event::History { peer: 10, messages: vec![chat(10, 10, "old", 100_000_000_000_000 - 5, 1), chat(10, 10, "new 1", 100_000_000_000_000 + 5, 2), chat(10, 1, "mine", 100_000_000_000_000 + 6, 3), chat(10, 10, "new 2", 100_000_000_000_000 + 7, 4)] });
        assert_eq!(c.unread_total(), 2, "only their newer messages, not mine and not the old one");
        assert_eq!(c.rows("", NOW)[0].name, "New messages - 1");
    }

    #[test]
    fn a_friend_with_a_new_message_moves_to_the_top() {
        let mut c = loaded();
        c.apply(Event::Whisper(chat(10, 10, "hi", 5, 1)));
        let rows = c.rows("", NOW);
        let names: Vec<_> = rows.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(names[..3], [(RowKind::Header, "New messages - 1"), (RowKind::Friend, "zed"), (RowKind::Header, "Friends - 2/3")]);
        assert_eq!(rows[1].unread, 1);
        assert!(!names[3..].iter().any(|(_, n)| *n == "zed"), "zed left the friends group");
        c.open_chat(10);
        assert!(c.rows("", NOW).iter().any(|r| r.name == "Friends - 2/3") && c.rows("", NOW).iter().filter(|r| r.name == "zed").count() == 1, "read: back in its group");
    }

    #[test]
    fn rows_order_online_then_away_then_offline_by_name() {
        let c = loaded();
        let rows = c.rows("", NOW);
        let names: Vec<_> = rows.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(names, [(RowKind::Header, "Friends - 2/3"), (RowKind::Friend, "Amy"), (RowKind::Friend, "bob"), (RowKind::Friend, "zed")]);
        assert_eq!(rows[1].sub, "In App");
        assert_eq!(rows[2].sub, "Away");
        assert_eq!(rows[3].sub, "Offline");
        assert_eq!(c.rows("ZE", NOW).len(), 2, "filter is case-insensitive and keeps one header");
    }

    #[test]
    fn requests_come_first() {
        let mut c = loaded();
        c.apply(Event::Received(vec![Invite { id: 5, name: "Carol#9".into(), note: None }]));
        c.apply(Event::Sent(vec![Invite { id: 6, name: "Dave#8".into(), note: None }]));
        let rows = c.rows("", NOW);
        assert_eq!((rows[0].kind, rows[0].name.as_str()), (RowKind::Header, "Friend requests - 2"));
        assert_eq!((rows[1].kind, rows[2].kind), (RowKind::Received, RowKind::Sent));
    }

    #[test]
    fn unread_counts_until_the_chat_is_opened() {
        let mut c = loaded();
        assert!(c.apply(Event::Whisper(chat(11, 11, "hi", 100, 1))).is_empty());
        c.apply(Event::Whisper(chat(11, 11, "there", 200, 2)));
        assert_eq!(c.unread_total(), 2);
        let asked = c.open_chat(11);
        assert!(matches!(asked.as_slice(), [Command::MarkRead { peer: 11 }, Command::History { peer: 11 }]));
        assert_eq!(c.unread_total(), 0);
        // While it is open a message is marked read at once instead of counted.
        let out = c.apply(Event::Whisper(chat(11, 11, "again", 300, 3)));
        assert!(matches!(out.as_slice(), [Command::MarkRead { peer: 11 }]));
        assert_eq!(c.unread_total(), 0);
        // History is asked once.
        c.close_chat();
        assert_eq!(c.open_chat(11).len(), 1);
    }

    #[test]
    fn messages_stay_ordered_and_an_echo_is_not_shown_twice() {
        let mut c = loaded();
        c.apply(Event::Whisper(chat(11, 11, "second", 200, 2)));
        c.apply(Event::History { peer: 11, messages: vec![chat(11, 1, "first", 100, 1), chat(11, 11, "second", 200, 2)] });
        c.apply(Event::Whisper(chat(11, 1, "first", 100, 1)));
        let texts: Vec<_> = c.messages(11).iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["first", "second"]);
        assert_eq!(c.unread_total(), 1, "only the one real incoming message counted");
    }

    #[test]
    fn going_offline_clears_presence_and_names_fall_back() {
        let mut c = loaded();
        c.apply(Event::Conversations(vec![(77, "Stranger#5".into())]));
        assert_eq!(c.name(77), "Stranger#5");
        assert_eq!(c.name(99), "Account 99");
        c.apply(Event::Offline { reason: "gone".into(), retrying: true });
        assert_eq!(c.status_of(11), Status::Offline);
        assert!(matches!(c.link, Link::Offline { retrying: true, .. }));
    }

    #[test]
    fn a_short_break_keeps_the_friends_as_they_were() {
        let online = || Event::Online { account: 1, battletag: None };
        let gone = |retrying| Event::Offline { reason: "gone".into(), retrying };
        let mut c = loaded();
        c.apply(online());
        c.apply(gone(true));
        let lost = c.lost_at.expect("a short break");
        c.apply(Event::Verifying);
        c.apply(gone(true));
        assert_eq!((c.lost_at, c.status_of(11)), (Some(lost), Status::Online), "a failed retry does not start the time again");
        c.end_break(lost + SHORT_BREAK - Duration::from_secs(1));
        assert_eq!(c.status_of(11), Status::Online);
        c.end_break(lost + SHORT_BREAK);
        assert_eq!((c.lost_at, c.status_of(11)), (None, Status::Offline), "gone for too long");

        let mut c = loaded();
        c.apply(online());
        c.apply(gone(true));
        c.apply(online());
        assert_eq!((c.lost_at, c.status_of(11)), (None, Status::Online));
        c.apply(gone(true));
        c.apply(gone(false));
        assert_eq!((c.lost_at, c.status_of(11)), (None, Status::Offline), "a refused login is shown at once");
    }

    #[test]
    fn a_friendship_is_told_in_its_largest_units() {
        let day = 86_400u64;
        let now = 1_900_000_000 * 1_000_000u64;
        let span = |days: u64| friendship(now, 1_900_000_000 - days * day).map(|(s, _)| s);
        assert_eq!(span(0).as_deref(), Some("Friends for less than a day"));
        assert_eq!(span(1).as_deref(), Some("Friends for 1 day"));
        assert_eq!(span(45).as_deref(), Some("Friends for 1 month"));
        assert_eq!(span(365).as_deref(), Some("Friends for 1 year"));
        assert_eq!(span(800).as_deref(), Some("Friends for 2 years and 2 months"));
        assert_eq!(span(2 * 365 + 364).as_deref(), Some("Friends for 2 years and 11 months"), "a month count never reaches 12");
        assert_eq!(friendship(now, 1_900_000_000 + 5), None, "a start in the future cannot be right");
    }
}
