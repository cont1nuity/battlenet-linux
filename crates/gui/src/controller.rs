use slint::ComponentHandle;
use bnet_core::config::{AfterLaunch, Config, DownloadKind, Game, Launcher, UpdateMode, config_path, typed_path};
use bnet_core::install::{Install, find_installs_with};
use bnet_core::modify::{Content, locales_in};
use bnet_core::throttle::RateLimiter;
use bnet_core::update::{self, Event, Flow, Options};
use bnet_core::social::{self, Social};
use bnet_core::{launch, login};
use crate::chat::Chats;
use crate::downloads::{self as dl, World};
use crate::problem::{self, explain};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CLEAN_BLOCKED: &str = "The disk space cannot be freed now: a version in this folder has an unfinished download. Finish or cancel it first.";

/// How long no program of a game has to run before it counts as closed: one of them may only start the next.
const GAME_GONE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

pub(crate) const PRODUCTS: &[&str] = &["wow", "wow_classic", "wow_classic_era", "wowt", "wowxptr", "wow_beta"];

/// How many bytes can go, and the products whose data is given up with them.
pub(crate) type Unused = (u64, Vec<String>);

pub(crate) enum Msg {
    /// Of an installed game, with the tags it was installed with.
    Status(String, Result<update::Status, String>, String),
    Progress(String, usize, usize, u64, u64, Flow),
    UpdateDone(String, Result<(), String>),
    /// An install is about to make these in its folder.
    New(String, Vec<String>),
    /// The folder of a cancelled install could not be emptied.
    ClearFailed(String),
    Started(String, Option<String>),
    /// A start waits until the game started before it in the same prefix has signed in.
    Waits(String, Option<String>),
    /// What Blizzard says about a game that has no executable yet.
    Executable(String, bnet_core::fresh::ProductInfo),
    /// Another start of the launcher asked for this one's window.
    ShowWindow,
    /// Games that run and that the launcher did not start.
    Running(Vec<(String, Option<String>)>),
    Exited(String, Option<String>, Result<(), String>),
    /// The game was to be closed before any program of it ran.
    NotStopped(String, Option<String>),
    LoginDone(String, Result<(), String>),
    WindowFailed(String),
    /// The user closed the login window.
    WindowClosed,
    Account(String, Result<Option<String>, String>),
    Icon(String, Option<crate::icons::RawIcon>),
    GameSvg(String, Vec<u8>),
    /// The articles on a game's news page, by the page's name; None when it could not be read.
    News(String, Option<Vec<crate::news::NewsItem>>),
    Avatar(u32, Option<crate::icons::RawIcon>),
    Web(crate::web::WebEvent),
    Gifts(Result<usize, String>),
    Lookup(String, Result<(), String>),
    /// The game that kept a lookup from being made has ended.
    LookupAgain(String),
    /// The game, whether something of it is in its folder, and whether `.build.info` leaves that out.
    NotInstalled(String, bool, Option<String>),
    /// The region asked, the version an outdated game has, and the one its update brings. The same twice if it is complete.
    Builds(String, String, String, String),
    /// `.build.info` lists the game again.
    Relisted(String),
    /// None if they could not be read.
    InstallSizes(String, Option<bnet_core::fresh::FileSizes>),
    FreeSpace(PathBuf, Option<u64>),
    InstallInfo(String, Result<(bnet_core::fresh::ProductInfo, Vec<(String, u16)>), String>),
    /// What can be changed about an installed game.
    ModifyInfo(String, Result<Arc<Content>, String>),
    /// With the number of the connection they belong to (`social_run`).
    SocialCreds(u32, Result<social::Credentials, String>),
    Social(u32, social::Event),
    /// The web page has a new picture to draw (X11).
    WebFrame,
    /// What the product database says about the upgrade of a version (none when it has none).
    Upgrade(String, Option<crate::official::Upgrade>),
    /// What the product database says about who has a game.
    Offer(String, crate::official::Offer),
    /// All offers were asked for; whether each came from the newest database.
    OffersAsked(bool),
    /// What in a game's folder no installed version needs any more.
    /// Whether the user asked for it comes last.
    Unused(String, Result<Unused, String>, bool),
    AppRelease(Result<Option<crate::selfupdate::Release>, String>),
    AppProgress(u8),
    AppInstalled(Result<(), String>),
    Contributors(Vec<String>),
}

/// Where the launcher's own update stands.
#[derive(Default)]
pub(crate) enum AppUpdate {
    #[default]
    Idle,
    Checking,
    Current,
    Available(crate::selfupdate::Release),
    /// The version being fetched, and the percent done.
    Downloading(String, u8),
    Installed(String),
    Failed(String),
}

#[derive(Default)]
pub(crate) enum Check {
    #[default]
    Unknown,
    /// No finished install in the game's folder yet (never installed, or interrupted).
    NotInstalled,
    Checking,
    Done(update::Status),
    Failed(String),
}

/// The game was deleted, and its Wine prefix too: asking for something in there would make it anew.
fn prefix_gone(game: &Game, st: &GameState) -> bool {
    // While it is checked, that is not known yet.
    matches!(st.check, Check::NotInstalled | Check::Checking) && !game.prefix.as_ref().is_some_and(|p| p.is_dir())
}

#[derive(Default)]
pub(crate) struct GameState {
    pub(crate) check: Check,
    /// Something of a game that is not installed is in its folder.
    pub(crate) files: bool,
    /// Its files are there, but `.build.info` leaves it out.
    pub(crate) unlisted: bool,
    /// The two versions of such an outdated game, once they are known.
    pub(crate) builds: Option<(String, String, String)>,
    pub(crate) updating: Option<Arc<AtomicBool>>,
    pub(crate) progress: Option<(usize, usize, u64, u64)>,
    pub(crate) flow: Flow,
    /// Bytes received and written so far, for the speeds.
    pub(crate) samples: VecDeque<(Instant, u64, u64)>,
    /// One for each game account it runs with.
    pub(crate) copies: Vec<GameCopy>,
    /// Current WoW license, once the helper has read it.
    pub(crate) account: Option<Option<String>>,
    pub(crate) account_busy: bool,
    /// A lookup failed; don't retry until something changes (login, refresh button).
    pub(crate) account_failed: bool,
    /// Asking the game service for the BattleTag and the license list.
    pub(crate) lookup_busy: bool,
    pub(crate) lookup_tried: bool,
    /// When its download started, so the scheduler knows which is the newest.
    pub(crate) started: Option<Instant>,
    /// When its download last began or ended: the main button does something else since.
    pub(crate) switched: Option<Instant>,
    /// Its download was told to stop and has not ended yet.
    pub(crate) cancelling: bool,
    /// The folder to empty once it has, and the Wine prefix to delete.
    pub(crate) clear: Option<(Game, Option<PathBuf>)>,
    /// What to delete the game with once its download has stopped.
    /// Its Wine prefix may only go if it is still the one the question named.
    pub(crate) delete: Option<(DownloadKind, Option<PathBuf>)>,
    /// What the last question about deleting named: what goes of the game, or the products whose data is given up.
    pub(crate) asked: Vec<String>,
    /// The folder its download writes to, kept so it still counts after the game is removed.
    pub(crate) download_folder: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct AddForm {
    pub(crate) name: String,
    pub(crate) root: String,
    pub(crate) product: String,
    pub(crate) region: String,
    pub(crate) prefix: String,
    pub(crate) detected: Vec<PathBuf>,
    /// The wine prefix Faugus uses for Battle.net, offered as the place to install to.
    pub(crate) faugus: Option<PathBuf>,
    /// Installs found in the libraries of Faugus and Lutris that are not in the list yet.
    pub(crate) imports: Vec<bnet_core::import::Imported>,
    /// The product's own configuration, once fetched (install mode).
    pub(crate) info: Option<bnet_core::fresh::ProductInfo>,
    /// The tags of its files, fetched with `info`.
    pub(crate) tags: Vec<(String, u16)>,
    pub(crate) info_busy: bool,
    /// The dialog's locale/package/folder fields already show `info`.
    pub(crate) info_applied: std::cell::Cell<bool>,
    /// How large its files are, fetched after `info`.
    pub(crate) sizes: Option<bnet_core::fresh::FileSizes>,
    pub(crate) sizes_busy: bool,
    /// The dialog already shows `sizes`.
    pub(crate) sizes_applied: std::cell::Cell<bool>,
    /// The folder last looked at and the free bytes there.
    pub(crate) free: (PathBuf, Option<u64>),
    pub(crate) free_busy: std::cell::Cell<bool>,
    /// The product the dialog was opened for from an installed version of the game, and that version's folder.
    pub(crate) sibling: Option<(String, PathBuf)>,
    /// The set-up game the dialog was opened to install, as it is saved.
    pub(crate) set_up: Option<(String, Game)>,
    /// Gone once another game is picked or the dialog closes.
    pub(crate) picked: Arc<()>,
}

impl AddForm {
    /// The set-up game to install, unless another one was picked since.
    pub(crate) fn again(&self) -> Option<&(String, Game)> {
        self.set_up.as_ref().filter(|(_, g)| g.product == self.product)
    }

    /// Where the game goes when `picked` is chosen. The folder it had is its own, whatever its name is and what else the
    /// player kept there.
    pub(crate) fn install_root(&self, picked: PathBuf, info: &bnet_core::fresh::ProductInfo) -> PathBuf {
        let had = self.again().is_some_and(|(_, g)| dl::folder_key(&g.root) == dl::folder_key(&picked));
        if had { picked } else { bnet_core::fresh::install_root(&picked, &self.product, info) }
    }

    /// Where the picked game is set up or its other versions are: the new one goes next to them.
    pub(crate) fn sibling_root(&self) -> Option<&Path> {
        let family = bnet_core::catalog::family_id;
        let own = self.again().map(|(_, g)| g.root.as_path());
        own.or_else(|| self.sibling.as_ref().filter(|(p, _)| family(p) == family(&self.product)).map(|(_, root)| root.as_path()))
    }
}

/// What is ticked in the Modify Install window.
#[derive(Default)]
pub(crate) struct ModifyForm {
    pub(crate) name: String,
    pub(crate) content: Option<Arc<Content>>,
    /// Free bytes where the game is.
    pub(crate) free: Option<u64>,
    /// No download has changed what is on the disk since the window was opened.
    unchanged: bool,
    /// `content` is from an earlier time, and what is on the disk is being counted again.
    pub(crate) counting: bool,
    pub(crate) error: Option<String>,
    pub(crate) languages: Vec<String>,
    /// The languages the game starts in; empty if it has none, `speech` also if it speaks the one of the text.
    pub(crate) text: String,
    pub(crate) speech: String,
    /// The user picked the text or speech language, now or earlier. One that is only shown is not saved: the game may be
    /// set to another one by the official client.
    text_picked: bool,
    speech_picked: bool,
    /// Ids of the optional packages.
    pub(crate) packages: Vec<String>,
}

impl ModifyForm {
    /// Shows what is installed, or what was picked before and is still to be downloaded.
    fn fill(&mut self, content: Arc<Content>, game: &Game) {
        self.free = bnet_core::fresh::free_space(&game.root);
        let tags = game.modify.as_ref().unwrap_or(&content.tags);
        let of = |kind| locales_in(tags, kind);
        let (texts, speeches) = (of("text"), of("speech"));
        let (text, speech) = login::locales_with(game, tags);
        self.text = if texts.is_empty() { String::new() } else { text };
        let own_speech = bnet_core::fresh::has_own_speech(&content.files.tags, &content.locales);
        self.speech = if speeches.is_empty() || !own_speech { String::new() } else { speech };
        (self.text_picked, self.speech_picked) = (game.locale.is_some(), game.speech.is_some());
        self.languages = content.locales.iter().filter(|l| texts.contains(l) || speeches.contains(l)).cloned().collect();
        self.packages = content.packages.iter().filter(|p| content.has(tags, p)).map(|p| p.id.clone()).collect();
        self.content = Some(content);
    }

    /// Ticks or unticks a language. The last one stays, and the game never starts in one that is not ticked.
    pub(crate) fn toggle_language(&mut self, locale: &str) {
        let Some(c) = &self.content else { return };
        let on = !self.languages.iter().any(|l| l == locale);
        if !on && self.languages.len() == 1 {
            return;
        }
        self.languages = c.locales.iter().filter(|l| if *l == locale { on } else { self.languages.contains(l) }).cloned().collect();
        for first in [&mut self.text, &mut self.speech] {
            if !first.is_empty() && !self.languages.contains(first) {
                first.clone_from(&self.languages[0]);
            }
        }
    }

    /// The game is to start in the ticked language at `i`.
    pub(crate) fn pick_language(&mut self, speech: bool, i: usize) {
        let Some(l) = self.languages.get(i).cloned() else { return };
        if speech {
            (self.speech, self.speech_picked) = (l, true);
        } else {
            (self.text, self.text_picked) = (l, true);
        }
    }

    fn save_languages(&self, game: &mut Game) {
        if self.text_picked && !self.text.is_empty() {
            game.locale = Some(self.text.clone());
        }
        // Without a speech language of its own the game speaks the one of the text.
        let (speech, picked) = if self.speech.is_empty() { (&self.text, self.text_picked) } else { (&self.speech, self.speech_picked) };
        if picked && !speech.is_empty() {
            game.speech = Some(speech.clone());
        }
    }

    pub(crate) fn toggle_package(&mut self, id: &str) {
        if self.packages.iter().any(|p| p == id) {
            self.packages.retain(|p| p != id);
        } else {
            self.packages.push(id.to_string());
        }
    }

    /// The `.build.info` tags for `packages` and the ticked languages (see `Content::tags_for`).
    pub(crate) fn tags(&self, packages: &[String]) -> Option<String> {
        self.content.as_ref()?.tags_for(&self.languages, &self.text, &self.speech, packages)
    }
}

pub(crate) struct InstallRequest {
    pub(crate) product: String,
    pub(crate) locale: String,
    /// None if the game speaks the language of the text.
    pub(crate) speech: Option<String>,
    pub(crate) root: String,
    pub(crate) region: String,
    pub(crate) prefix: String,
    pub(crate) skip: Vec<String>,
}

pub(crate) struct LoginForm {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) error: Option<String>,
    pub(crate) busy: bool,
    /// The built-in login window is open; the paste form is the fallback.
    pub(crate) window: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    General,
    Downloads,
    GameSettings,
    Interface,
    About,
}

pub(crate) struct App {
    pub(crate) cfg: Config,
    pub(crate) cfg_path: PathBuf,
    pub(crate) selected: Option<String>,
    pub(crate) states: HashMap<String, GameState>,
    pub(crate) tx: Arc<Mutex<Sender<Msg>>>,
    pub(crate) rx: Receiver<Msg>,
    pub(crate) win: slint::Weak<crate::MainWindow>,
    pub(crate) runtimes: Vec<bnet_proton::Runtime>,
    pub(crate) add: Option<AddForm>,
    pub(crate) login: Option<LoginForm>,
    /// The unfinished install whose cancelling is being asked about, and whether the game goes either way.
    pub(crate) cancel_ask: Option<(String, bool, Vec<PathBuf>, Option<PathBuf>)>,
    /// The games to ask about deleting their unused data, one after the other, and how much it is once that is counted.
    pub(crate) unused_ask: Vec<(String, Option<Unused>)>,
    /// The game that is asked about whether to delete it.
    pub(crate) delete_ask: Option<(String, bnet_core::cleanup::Deletion, Option<PathBuf>)>,
    pub(crate) settings: Option<Tab>,
    pub(crate) error: Option<String>,
    pub(crate) limiter: Arc<RateLimiter>,
    pub(crate) icons: HashMap<String, slint::Image>,
    pub(crate) icon_requested: HashSet<String>,
    pub(crate) chat: Chats,
    pub(crate) social: Option<Social>,
    /// Credentials for the chat connection are being prepared.
    pub(crate) social_busy: bool,
    /// Counts up when a connection is dropped: what it still sends is not about the next one.
    pub(crate) social_run: u32,
    pub(crate) chat_filter: String,
    pub(crate) pop_filter: String,
    /// Games waiting for the chat connection to make their login token: name, the game's program code, since when, why.
    pub(crate) token_wait: Vec<(String, u64, Instant, Wanted)>,
    /// Sidebar groups folded shut.
    /// The library on the Games tab: 0 the account's, 1 installed, 2 favorites, 3 everything; and the words it is searched for.
    pub(crate) lib_filter: i32,
    pub(crate) lib_search: String,
    /// A version of the selected game's family that is not set up: (the selected game, the version's product). Its page
    /// offers to install it next to the others.
    pub(crate) virtual_version: Option<(String, String)>,
    /// What the service says about each game account (by number), and when it was last asked.
    pub(crate) account_status: HashMap<u64, Result<social::AccountStatus, String>>,
    account_asked: HashMap<u64, Instant>,
    /// The game whose settings are open in the settings dialog.
    pub(crate) gs_open: Option<String>,
    /// They changed on their own, so what the dialog shows is old.
    pub(crate) gs_changed: std::cell::Cell<bool>,
    /// The open Modify Install window.
    pub(crate) modify: Option<ModifyForm>,
    /// What that window found out about a game (folder, product, region), until a download changes what is on the disk.
    modify_known: HashMap<(PathBuf, String, String), Arc<Content>>,
    /// Held while games are looked up for that window ahead of time.
    modify_ahead: Arc<Mutex<()>>,
    pub(crate) tray: Option<crate::tray::TrayHandle>,
    pub(crate) tray_rx: Receiver<crate::tray::TrayEvent>,
    tray_menu: (bool, Vec<(String, String)>),
    avatar_tx: Option<tokio::sync::mpsc::UnboundedSender<u32>>,
    pub(crate) avatar_images: HashMap<u32, slint::Image>,
    avatar_asked: HashSet<u32>,
    web: Option<crate::web::WebProc>,
    /// Who is waiting for a login ticket the service was asked to make. Tickets work once, so each sign-in gets its own.
    ticket_wants: std::collections::VecDeque<TicketFor>,
    /// A ticket for the web helper's start, never shown or logged.
    web_ticket: Option<social::Secret>,
    /// The running web helper was given a ticket to sign in with.
    web_has_ticket: bool,
    /// What the web view shows now.
    web_ctx: Option<WebCtx>,
    pub(crate) shop_url: Option<String>,
    news_url: Option<String>,
    /// The news page of the selected game: its name on the site, the articles found, and when they were asked for.
    pub(crate) news_slug: Option<String>,
    pub(crate) news_items: Vec<crate::news::NewsItem>,
    news_busy: bool,
    news_ok: bool,
    news_at: Option<Instant>,
    pub(crate) web_url: String,
    pub(crate) web_loading: bool,
    pub(crate) web_nav: (bool, bool),
    /// Size of the view in points, and the screen scale.
    web_size: (f32, f32, f32),
    web_idle_since: Option<Instant>,
    web_started: bool,
    /// Where the page area is, in the window's logical pixels.
    pub(crate) web_geom: Option<(f32, f32, f32, f32)>,
    /// The page shows (it does not while something is drawn over it).
    web_shown: bool,
    /// The pointer the page asked for, as a number the window understands (see `cursor_code`).
    pub(crate) web_cursor: i32,
    /// The avatar picker, while it is open: the avatars on offer and the game shown.
    pub(crate) picker: Option<(crate::avatars::Catalog, usize)>,
    /// An avatar change waiting to show up in the account's own presence.
    avatar_wait: Option<(u32, Instant)>,
    /// When to write the presence summary to the chat log, after a connection settled.
    diag_due: Option<Instant>,
    /// Gifts waiting, once known, and when to look again.
    pub(crate) gifts: Option<usize>,
    gifts_due: Option<Instant>,
    gifts_busy: bool,
    /// The expansion to offer for versions that have one, by product.
    pub(crate) upgrades: HashMap<String, crate::official::Upgrade>,
    /// Who has which game, by the first product of its family, and what the account has, once the service said it.
    pub(crate) offers: HashMap<String, crate::official::Offer>,
    offers_due: Instant,
    possessions: Option<social::Possessions>,
    pub(crate) app_update: AppUpdate,
    /// The window about the launcher's update is open, and the result of a check the user asked for is awaited.
    pub(crate) update_popup: bool,
    update_manual: bool,
    /// Where the new version was saved, when it is not a replacement of the running AppImage.
    pub(crate) update_saved: Option<std::path::PathBuf>,
    /// The version the user said "later" to, so it is not offered again until the launcher restarts.
    update_dismissed: Option<String>,
    update_due: Instant,
    /// The people shown on the About page, once asked for.
    pub(crate) contributors: Vec<String>,
    contributors_asked: bool,
    /// The version the launcher was updated from, until the changes have been shown.
    pub(crate) whats_new: Option<String>,
    /// The Battle.net icon, for windows opened later.
    pub(crate) app_icon: Option<crate::icons::RawIcon>,
    /// Downloads started with start now since the last game started, which run even while "pause while playing" holds
    /// the rest.
    pub(crate) forced: Vec<String>,
    /// Folders of the games found running, the ones this launcher did not start included, and when it last looked.
    playing_found: Vec<PathBuf>,
    playing_scanned: Option<Instant>,
    running_looked: Option<Instant>,
    running_look: Option<std::thread::JoinHandle<()>>,
    /// Some game ran when the queue last looked.
    was_playing: bool,
    /// Not a preview, which starts no downloads.
    pub(crate) live: bool,
    /// The game whose page the launcher opened by itself at the start, until another page is opened.
    pub(crate) reopened: Option<String>,
    /// The queue as last saved, so a change to it is written.
    queue_saved: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TicketFor {
    Gifts,
    WebStart,
    /// The running web helper, which used up its ticket.
    WebLive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WebCtx {
    Shop,
    News,
    Gifts,
}

pub(crate) fn cache_dir(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join(name))
}

/// Where the Modify Install window keeps what it found out about a game.
fn modify_file(product: &str) -> Option<PathBuf> {
    Some(cache_dir("modify")?.join(format!("{product}.json")))
}

pub(crate) fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bnet-client")
}

/// The window's number (see `Web.cursor`) for a CSS cursor name.
fn cursor_code(name: &str) -> i32 {
    match name {
        "pointer" => 1,
        "text" | "vertical-text" => 2,
        "wait" | "progress" => 3,
        "not-allowed" | "no-drop" => 4,
        "grab" => 5,
        "grabbing" => 6,
        "move" | "all-scroll" => 7,
        "crosshair" => 8,
        "help" => 9,
        "col-resize" | "ew-resize" => 10,
        "row-resize" | "ns-resize" => 11,
        _ => 0,
    }
}

pub(crate) fn human_bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{v:.0} {}", U[i]) } else { format!("{v:.1} {}", U[i]) }
}

/// A running copy of a game.
#[derive(Default)]
pub(crate) struct GameCopy {
    /// The game account the launcher started it with, or `launch::NO_ACCOUNT`. None when something else started it.
    pub(crate) started_as: Option<String>,
    /// The one it is taken to play with: None is the one picked, until another one is.
    pub(crate) account: Option<String>,
    pub(crate) stopping: bool,
    /// It waits for its login, or for another start.
    pub(crate) waiting: bool,
    /// It waits for another start.
    pub(crate) behind: bool,
    /// When it was found running.
    pub(crate) found: Option<Instant>,
    /// Set by closing it: a start that still waits is not made.
    pub(crate) called_off: Arc<AtomicBool>,
}

pub(crate) enum Wanted {
    /// With this game account.
    Play(Option<String>),
    Lookup,
}

/// Removes and returns the items matching `f`, keeping the order of the rest.
fn take_where<T>(v: &mut Vec<T>, f: impl Fn(&T) -> bool) -> Vec<T> {
    let (hit, keep) = std::mem::take(v).into_iter().partition(|x| f(x));
    *v = keep;
    hit
}

/// The system's new-message sound, through whichever sound tool is installed.
fn play_message_sound() {
    use std::process::{Command, Stdio};
    let quiet = |mut c: Command| c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let file = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga";
    let mut canberra = Command::new("canberra-gtk-play");
    canberra.args(["-i", "message-new-instant", "-d", "Battle.net"]);
    let child = quiet(canberra).or_else(|_| quiet({ let mut c = Command::new("pw-play"); c.arg(file); c })).or_else(|_| quiet({ let mut c = Command::new("paplay"); c.arg(file); c }));
    if let Ok(mut child) = child {
        std::thread::spawn(move || { let _ = child.wait(); });
    }
}

/// A desktop notification for a new message, through the system's `notify-send` when there is one.
fn desktop_notice(from: &str, text: &str) {
    let body: String = text.chars().take(200).collect();
    let icon = crate::desktop::icon_path().map_or_else(|| "bnet-client".to_string(), |p| p.display().to_string());
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=Battle.net", "--hint=string:desktop-entry:bnet-client", &format!("--icon={icon}"), "--category=im.received", "--", from, &body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut c| std::thread::spawn(move || { let _ = c.wait(); }));
}

/// Keeps a short record of the chat connection's ups and downs next to the other state files.
fn chat_log(e: &social::Event) {
    let line = match e {
        social::Event::Online { .. } => "online".to_string(),
        social::Event::Verifying => "security check requested".to_string(),
        social::Event::Offline { reason, retrying } => format!("offline: {reason} (retrying: {retrying})"),
        social::Event::Diag(line) => line.clone(),
        social::Event::Failed(e) => format!("failed: {e}"),
        _ => return,
    };
    login::note_chat(&line);
}

/// Stands in for a game when there is none: chat and the shop need only the region of the account.
pub(crate) fn account_game(region: String) -> Game {
    Game { product: "wow".into(), root: PathBuf::new(), region, prefix: None, runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None }
}

/// Finishes a login with the token: the game's login when there is a game, else the account's alone.
fn finish_login(game: Option<&Game>, name: &str, token: &str) -> Result<(), String> {
    match game {
        Some(g) => login::finish_login(g, name, token).map(|_| ()),
        None => login::finish_app_login(token),
    }
    .map_err(|e| format!("{e:#}"))
}

/// Runs background work, turning a panic into an error the window can show instead of a silently dead job.
fn guarded<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(anyhow::anyhow!("internal error, details are in {}", login::logs_dir().join("crash.log").display())))
}

/// Bytes per second from the network and to the disk, averaged over a download's samples. Nothing until they span two
/// seconds: the first pieces would make any speed look possible.
pub(crate) fn speeds(samples: &VecDeque<(Instant, u64, u64)>) -> Option<(f64, f64)> {
    let ((t0, r0, w0), (t1, r1, w1)) = (samples.front()?, samples.back()?);
    let secs = t1.duration_since(*t0).as_secs_f64();
    (secs >= 2.0).then(|| (r1.saturating_sub(*r0) as f64 / secs, w1.saturating_sub(*w0) as f64 / secs))
}

/// Seconds until a download is finished: the rest at the speed it comes in, which storing it already slows down, then
/// the files written after it at the speed the disk has shown.
pub(crate) fn time_left(bytes: u64, speed: Option<f64>, flow: &Flow) -> Option<f64> {
    let download = if bytes == 0 { 0.0 } else { bytes as f64 / speed.filter(|s| *s > 1.0)? };
    let files = match (flow.files_left, flow.written) {
        (0, _) => 0.0,
        (_, 0) => return None,
        (left, written) => left as f64 * flow.writing.as_secs_f64() / written as f64,
    };
    Some(download + files)
}

/// Fraction done and the status line of a download; tolerant of a byte count past the total.
pub(crate) fn progress_line(done: u64, total: u64, speed: Option<f64>, flow: &Flow) -> (f32, String) {
    let done = done.min(total);
    let frac = if total == 0 { 0.0 } else { done as f32 / total as f32 };
    let rate = speed.map(|s| format!("{}/s", human_bytes(s))).unwrap_or_else(|| "...".into());
    let eta = speed.and_then(|_| time_left(total - done, speed, flow)).map(|s| format!(" - {} left", human_eta(s))).unwrap_or_default();
    (frac, format!("{:.0}%   {} of {}   {rate}{eta}", frac * 100.0, human_bytes(done as f64), human_bytes(total as f64)))
}

pub(crate) fn human_eta(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}h {:02}m", s / 3600, s % 3600 / 60) } else if s >= 60 { format!("{}m {:02}s", s / 60, s % 60) } else { format!("{s}s") }
}

impl App {
    pub(crate) fn new(win: slint::Weak<crate::MainWindow>, live: bool) -> Self {
        let (tx, rx) = channel();
        let (tray_tx, tray_rx) = channel();
        let tray = if live { crate::tray::spawn(tray_tx) } else { None };
        let cfg_path = config_path();
        let (mut cfg, error) = match Config::load(&cfg_path) {
            Ok(c) => (c, None),
            Err(e) => {
                let told = explain("The settings could not be read", &format!("{e:#}"));
                let kept = Config::keep_unreadable(&cfg_path).ok().and_then(|p| Some(p.file_name()?.display().to_string()));
                let text = kept.map_or(told, |k| format!("Your settings cannot be read, so the defaults are used. Quit the launcher before you repair {k} and put it back."));
                (Config::default(), Some(text))
            }
        };
        cfg.fill_region();
        let deleting: Vec<String> = std::mem::take(&mut cfg.deleting).iter().filter_map(|n| cfg.games.get(n)).map(|g| bnet_core::catalog::product_label(&g.product)).collect();
        // After an update the changes are shown once; a config that could not be read is not written over.
        let (mut whats_new, mut version_changed) = (None, false);
        let current = crate::selfupdate::VERSION;
        if error.is_none() && cfg.settings.last_seen_version != current {
            let previous = std::mem::replace(&mut cfg.settings.last_seen_version, current.to_string());
            if cfg.settings.show_whats_new && !previous.is_empty() && crate::selfupdate::newer(current, &previous) {
                whats_new = Some(previous);
            }
            version_changed = true;
        }
        // Games imported before this was done at import still lack their executable.
        let filled = error.is_none() && bnet_core::import::fill_from_client(&mut cfg);
        let mut app = Self {
            selected: None,
            limiter: RateLimiter::new(cfg.settings.effective_limit(false)),
            cfg,
            cfg_path,
            states: HashMap::new(),
            tx: Arc::new(Mutex::new(tx)),
            rx,
            win,
            runtimes: bnet_proton::discover_runtimes(),
            add: None,
            login: None,
            cancel_ask: None,
            unused_ask: vec![],
            delete_ask: None,
            settings: None,
            error,
            icons: HashMap::new(),
            icon_requested: HashSet::new(),
            chat: Chats::default(),
            social: None,
            social_busy: false,
            social_run: 0,
            chat_filter: String::new(),
            pop_filter: String::new(),
            token_wait: Vec::new(),
            lib_filter: 0,
            lib_search: String::new(),
            virtual_version: None,
            account_status: HashMap::new(),
            account_asked: HashMap::new(),
            gs_open: None,
            gs_changed: std::cell::Cell::new(false),
            modify: None,
            modify_known: HashMap::new(),
            modify_ahead: Arc::default(),
            tray,
            tray_rx,
            tray_menu: (false, vec![]),
            avatar_tx: None,
            avatar_images: HashMap::new(),
            avatar_asked: HashSet::new(),
            web: None,
            ticket_wants: Default::default(),
            web_ticket: None,
            web_has_ticket: false,
            web_ctx: None,
            shop_url: None,
            news_url: None,
            news_slug: None,
            news_items: Vec::new(),
            news_busy: false,
            news_ok: false,
            news_at: None,
            web_url: String::new(),
            web_loading: false,
            web_nav: (false, false),
            web_size: (0.0, 0.0, 1.0),
            web_idle_since: None,
            web_started: false,
            web_geom: None,
            web_shown: false,
            web_cursor: 0,
            picker: None,
            avatar_wait: None,
            diag_due: None,
            gifts: None,
            gifts_due: None,
            gifts_busy: false,
            upgrades: HashMap::new(),
            offers: HashMap::new(),
            offers_due: Instant::now(),
            possessions: None,
            app_update: AppUpdate::Idle,
            update_popup: false,
            update_manual: false,
            update_saved: None,
            update_dismissed: None,
            // A while after start, so the check does not compete with the window coming up; never in a test.
            update_due: Instant::now() + if live { Duration::from_secs(20) } else { Duration::from_secs(365 * 24 * 3600) },
            contributors: crate::selfupdate::CONTRIBUTORS.iter().map(|s| s.to_string()).collect(),
            contributors_asked: false,
            whats_new,
            app_icon: None,
            forced: Vec::new(),
            playing_found: Vec::new(),
            playing_scanned: None,
            running_looked: None,
            running_look: None,
            was_playing: false,
            live,
            reopened: None,
            queue_saved: Vec::new(),
        };
        app.queue_saved = app.cfg.queue.clone();
        let games = &app.cfg.games;
        dl::prune(&mut app.cfg.queue, &mut app.cfg.downloads, |n| games.contains_key(n));
        dl::retry_failed(&mut app.cfg.queue, &mut app.cfg.downloads);
        if !deleting.is_empty() {
            app.error = Some(format!("The launcher was closed before this was deleted completely: {}. Delete it again if it is still there.", deleting.join(", ")));
        }
        if version_changed || filled || !deleting.is_empty() {
            app.save();
        }
        let send = app.sender();
        app.avatar_tx = Some(crate::avatars::spawn(move |id, icon| send(Msg::Avatar(id, icon))));
        for name in app.cfg.games.keys().cloned().collect::<Vec<_>>() {
            app.check(&name);
        }
        if live {
            app.prepare_modify();
        }
        // The queue goes on where it was.
        app.end_unavailable();
        app.pump();
        app
    }

    /// Looks for games that something else started, or that ran before the launcher did. All of /proc is read for it, so
    /// not on this thread.
    fn find_running(&mut self) {
        self.running_looked = Some(Instant::now());
        let games = self.cfg.games.clone();
        let known: Vec<_> = self.states.iter().flat_map(|(n, s)| s.copies.iter().map(|c| (n.clone(), c.started_as.clone()))).collect();
        let send = self.sender();
        self.running_look = Some(std::thread::spawn(move || {
            let mut found = launch::running(&games);
            // One of those can have ended meanwhile.
            found.retain(|f| !known.contains(f));
            if !found.is_empty() {
                send(Msg::Running(found));
            }
        }));
    }

    /// Shows a game as running that the launcher did not start, until it has ended.
    fn found_running(&mut self, name: String, account: Option<String>) {
        let Some(game) = self.cfg.games.get(&name).cloned() else { return };
        let st = self.states.entry(name.clone()).or_default();
        if st.copies.iter().any(|c| c.started_as == account) {
            return;
        }
        let known = account.clone().filter(|a| a != launch::NO_ACCOUNT);
        st.copies.push(GameCopy { started_as: account.clone(), account: known, found: Some(Instant::now()), ..Default::default() });
        self.button_switched(&name, &account);
        let send = self.sender();
        std::thread::spawn(move || {
            // It may not have signed in yet: the launcher can have been opened again right after the start.
            let lock = launch::start_turn(&game);
            let turn = if launch::signed_in(&game, account.as_deref()) { None } else { lock.try_lock().ok() };
            let r = launch::wait(&game, account.as_deref(), None, GAME_GONE, turn).map_err(|e| e.to_string());
            send(Msg::Exited(name, account, r));
        });
    }

    /// The running copy the game's page is about: the one the launcher started with the picked game account, any of its
    /// own while none is picked.
    pub(crate) fn copy(&self, name: &str) -> Option<&GameCopy> {
        let copies = self.states.get(name).map(|s| &s.copies).filter(|c| !c.is_empty())?;
        let picked = self.account(name).and_then(|s| s.choice(&self.cfg.games.get(name)?.product));
        copies.iter().filter(|c| c.started_as.is_some()).filter(|c| picked.is_none() || c.account.is_none() || c.account == picked).min_by_key(|c| (c.started_as != picked, c.stopping))
    }

    /// The running copy that something else started. Nobody knows its account, so the game can be started beside it.
    pub(crate) fn outside(&self, name: &str) -> Option<&GameCopy> {
        self.states.get(name)?.copies.iter().find(|c| c.started_as.is_none())
    }

    /// The running copy a click closes that is not made on the game's page: that one, else any other.
    pub(crate) fn copy_to_close(&self, name: &str) -> Option<&GameCopy> {
        self.copy(name).filter(|c| !c.stopping).or_else(|| self.states.get(name)?.copies.iter().find(|c| !c.stopping))
    }

    pub(crate) fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static + use<> {
        let tx = self.tx.clone();
        move |m| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(m);
            }
        }
    }

    /// Keeps the window's size for the next start: only a real size, and while maximized the size it had before.
    pub(crate) fn remember_window(&mut self, (w, h, maximized): (u32, u32, bool)) {
        let s = &mut self.cfg.settings;
        let (w, h) = if maximized { (s.window_width, s.window_height) } else { (w, h) };
        if w < crate::ui::MIN_WINDOW.0 || h < crate::ui::MIN_WINDOW.1 || (s.window_width, s.window_height, s.window_maximized) == (w, h, maximized) {
            return;
        }
        (s.window_width, s.window_height, s.window_maximized) = (w, h, maximized);
        self.save();
    }

    /// Keeps the open game for the next start, in the file only if that opens it.
    pub(crate) fn remember_game(&mut self) {
        if self.reopened != self.selected {
            self.reopened = None;
        }
        let Some(name) = self.selected.clone().filter(|n| self.cfg.games.contains_key(n)) else { return };
        let version = self.virtual_version.clone().filter(|(n, _)| *n == name).map(|(_, product)| product);
        let s = &mut self.cfg.settings;
        if (s.last_game.as_ref(), &s.last_version) != (Some(&name), &version) {
            (s.last_game, s.last_version) = (Some(name), version);
            if s.start_page == bnet_core::config::StartPage::Last {
                self.save();
            }
        }
    }

    /// Opens what the settings want to see at the start; without the last game that is "My Games".
    pub(crate) fn open_start_page(&mut self) {
        use bnet_core::config::StartPage;
        let s = self.cfg.settings.clone();
        self.lib_filter = match s.start_page {
            StartPage::Installed => 1,
            StartPage::Favorites => 2,
            StartPage::Mine | StartPage::Last => 0,
        };
        let Some(name) = s.last_game.filter(|n| s.start_page == StartPage::Last && self.cfg.games.contains_key(n)) else { return };
        let shown = self.version_entries(bnet_core::catalog::family_id(&self.cfg.games[&name].product));
        self.virtual_version = s.last_version.filter(|v| shown.iter().any(|(_, _, p)| p == v)).map(|v| (name.clone(), v));
        self.selected = Some(name);
        self.reopened = self.selected.clone();
    }

    pub(crate) fn save(&mut self) {
        self.cfg.fill_update_modes();
        match self.cfg.save(&self.cfg_path) {
            Ok(()) => self.queue_saved = self.cfg.queue.clone(),
            Err(e) => self.error = Some(explain("The settings could not be saved", &format!("{e:#}"))),
        }
    }

    /// Keeps the tags the game is installed with, for when its row in `.build.info` goes or it is installed again.
    fn remember_tags(&mut self, name: &str, tags: &str) {
        if let Some(g) = self.cfg.games.get_mut(name).filter(|g| !tags.is_empty() && g.installed_tags.as_deref() != Some(tags)) {
            g.installed_tags = Some(tags.into());
            self.save();
        }
    }

    pub(crate) fn check(&mut self, name: &str) {
        // The tests do not ask Blizzard.
        if cfg!(test) {
            return;
        }
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        self.states.entry(name.into()).or_default().check = Check::Checking;
        let pending = dl::pending(&game, self.cfg.downloads.get(name));
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            let inst = Install::open(&game.root).ok();
            let finished = inst.as_ref().and_then(|i| i.info.product(&game.product)).filter(|r| !r.build_key.is_empty()).map(|r| r.tags.clone());
            let Some(tags) = finished else {
                let files = inst.as_ref().is_some_and(|i| i.has(&game.product));
                let waits = inst.filter(|i| i.unlisted().contains(&game.product));
                let relist = waits.is_some() && !pending;
                send(Msg::NotInstalled(name.clone(), files, waits.as_ref().map(|i| i.tags_of(&game).unwrap_or_default())));
                let (Some(i), Ok(rt)) = (waits, tokio::runtime::Builder::new_current_thread().enable_all().build()) else { return };
                // `.build.info` does not tell its version, but its program does.
                let old = launch::find_exe(&i.play_dir(&game.product), &game.product, game.exe.as_deref()).ok().and_then(|e| crate::icons::exe_version(&e));
                let builds = old.and_then(|old| Some((old, rt.block_on(update::remote_version(&game.region, &game.product)).ok()?.versions_name)));
                let tell = || {
                    if let Some((old, new)) = builds.clone() {
                        send(Msg::Builds(name.clone(), game.region.clone(), old, new));
                    }
                };
                if builds.as_ref().is_some_and(|(old, new)| old != new) {
                    tell();
                }
                if relist {
                    match rt.block_on(update::relist(&game)) {
                        Ok(update::Relist::Listed) => {
                            login::note_launcher(&format!("{name}: complete, so .build.info lists it again"));
                            send(Msg::Relisted(name));
                        }
                        // Only now it is known that it needs no update, although its program is the newest.
                        Ok(update::Relist::InUse) => tell(),
                        Ok(update::Relist::Incomplete) => {}
                        Err(e) => login::note_launcher(&format!("{name}: could not see whether it is complete: {e:#}")),
                    }
                }
                return;
            };
            let r = (|| -> anyhow::Result<update::Status> {
                let inst = Install::open(&game.root)?;
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                // One added from a folder, with no official client in its prefix to tell its executable.
                if game.exe.is_none() && !game.product.starts_with("wow") {
                    match rt.block_on(async { bnet_core::fresh::product_info(&bnet_core::fresh::fetch_remote(&game.region, &game.product).await?).await }) {
                        Ok(info) => send(Msg::Executable(name.clone(), info)),
                        Err(e) => login::note_import(&format!("the executable of {} is unknown: {e:#}", game.product)),
                    }
                }
                rt.block_on(update::status(&inst, &game))
            })();
            send(Msg::Status(name, r.map_err(|e| format!("{e:#}")), tags));
        });
    }

    pub(crate) fn play(&mut self, name: &str) {
        // The click can be for what a button said before a start from the tray.
        if self.copy(name).is_some() || self.refused(name) {
            return;
        }
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        // Until a download marks the game playable, its folder stays shut while one runs there.
        if self.folder_downloading(name) {
            return;
        }
        let st = self.states.entry(name.into()).or_default();
        let account = login::account_login(&game, name).and_then(|s| s.license_for(&game.product, st.account.clone().flatten().as_deref()));
        let started_as = Some(account.clone().unwrap_or_else(|| launch::NO_ACCOUNT.into()));
        st.copies.push(GameCopy { started_as: started_as.clone(), account, waiting: true, ..Default::default() });
        st.switched = Some(Instant::now());
        let family = bnet_core::catalog::family_id(&game.product).to_string();
        if self.cfg.settings.last_played.insert(family, name.into()).is_none_or(|before| before != name) {
            self.save();
        }
        // Holds back downloads into its folder, or all of them with "pause while playing".
        self.pump();
        // The service wants a fresh login token for each start. The chat connection can make it, which avoids a
        // second sign-in (that is what the service asks security checks of).
        let online = game.uses_launcher_login() && self.chat_makes_login(&game);
        if let (true, Ok(key)) = (online, login::launch_key(&game)) {
            let title = bnet_core::bgs::program_code(&key);
            self.token_wait.push((name.to_string(), title, Instant::now(), Wanted::Play(started_as)));
            self.chat_send(social::Command::GameToken { title });
            return;
        }
        self.launch(name, started_as, None);
    }

    /// Starts the game, with a login token the chat connection just made or, without one, a new sign-in for it.
    fn launch(&mut self, name: &str, account: Option<String>, minted: Option<social::Secret>) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let Some(copy) = self.states.get(name).and_then(|s| s.copies.iter().find(|c| c.started_as == account)) else { return };
        let called_off = copy.called_off.clone();
        let log_path = login::logs_dir().join(format!("{name}.log"));
        let send = Arc::new(self.sender());
        let name = name.to_string();
        std::thread::spawn(move || {
            let lock = launch::start_turn(&game);
            let mut told = false;
            let turn = loop {
                match lock.try_lock() {
                    Err(std::sync::TryLockError::WouldBlock) if !called_off.load(Ordering::Relaxed) => {
                        if !std::mem::replace(&mut told, true) {
                            send(Msg::Waits(name.clone(), account.clone()));
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                    turn => break turn.ok(),
                }
            };
            let fresh = match &minted {
                _ if called_off.load(Ordering::Relaxed) => return send(Msg::Exited(name, account, Ok(()))),
                Some(t) => login::store_minted_game_login(&game, &name, t.expose()).map(|_| true),
                None => login::prepare_launch(&game, &name),
            };
            let stored = fresh.unwrap_or_else(|e| {
                login::note_chat(&format!("no fresh game login, using the saved one: {e:#}"));
                false
            });
            // Else the game could sign in where another version of it did, or with that one's game account.
            if let Err(e) = login::keep_versions_apart(&game, &name, account.as_deref().filter(|a| *a != launch::NO_ACCOUNT), stored) {
                login::note_launcher(&format!("{name}: the region or game account was not set: {e:#}"));
                // It would play where the running one does, or with its account.
                if login::version_running(&game) {
                    return send(Msg::Exited(name, account, Err("the region or game account could not be set while the game runs".into())));
                }
            }
            if called_off.load(Ordering::Relaxed) {
                return send(Msg::Exited(name, account, Ok(())));
            }
            match launch::start(&game, account.as_deref(), &[], Some(&log_path)) {
                Ok(mut c) => {
                    send(Msg::Started(name.clone(), account.clone()));
                    let r = launch::wait(&game, account.as_deref(), Some(&mut c), GAME_GONE, turn).map_err(|e| e.to_string());
                    send(Msg::Exited(name, account, r));
                    // Proton may outlive the game; it is still ours to collect when it ends.
                    let _ = c.wait();
                }
                Err(e) => send(Msg::Exited(name, account, Err(format!("{e:#}")))),
            }
        });
    }

    /// Loads each game's icon from its executable, off the UI thread, and sets the launcher's own icon.
    pub(crate) fn request_icons(&mut self) {
        let mut wanted: Vec<(String, PathBuf)> = Vec::new();
        for (n, g) in &self.cfg.games {
            // Not while it is being installed or updated: the executable is missing or half written, and a failed
            // look is not repeated.
            if self.states.get(n).is_some_and(|s| s.updating.is_some()) {
                continue;
            }
            if let Some(exe) = Install::open(&g.root).ok().map(|i| i.play_dir(&g.product)).and_then(|d| launch::find_exe(&d, &g.product, g.exe.as_deref()).ok()).filter(|e| e.is_file()) {
                wanted.push((format!("game:{n}"), exe));
            }
        }
        // Pictures of the games that are not installed, for the friends playing them.
        let missing: Vec<&'static str> = bnet_core::catalog::ICON_PRODUCTS.iter().copied().filter(|p| self.avatar_tx.is_some() && self.icon_requested.insert(format!("web:{p}"))).collect();
        if !missing.is_empty() {
            let send = self.sender();
            std::thread::spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                rt.block_on(async move {
                    let client = crate::official::client(bnet_client_webproto::APP_USER_AGENT);
                    for p in missing {
                        if let Some(svg) = crate::icons::game_svg(&client, p).await {
                            send(Msg::GameSvg(format!("web:{p}"), svg));
                        }
                    }
                });
            });
        }
        // What the official launcher shows: a poster for every game on the library, and for the games set up here the
        // small icon and, for the selected one, the art of its page.
        if self.avatar_tx.is_some() {
            use crate::official::Want;
            let mut jobs: Vec<(String, Want)> = Vec::new();
            // Betas end and test realms open while the launcher runs.
            let offer = Instant::now() >= self.offers_due;
            if offer {
                // Not again before `OffersAsked`: on a network that hangs this takes long.
                self.offers_due = Instant::now() + Duration::from_secs(3600);
            }
            for f in bnet_core::catalog::families() {
                let card = self.icon_requested.insert(format!("card:{f}"));
                if card || offer {
                    jobs.push((f.to_string(), Want { card, offer, ..Want::default() }));
                }
            }
            for g in self.cfg.games.values() {
                if self.icon_requested.insert(format!("official:{}", g.product)) {
                    jobs.push((g.product.clone(), Want { icon: true, ..Want::default() }));
                }
            }
            // The page's own art, and that of the versions shown beside it.
            for product in self.page_product().into_iter().chain(self.cfg.settings.side_by_side.iter().cloned()) {
                if self.icon_requested.insert(format!("panel:{product}")) {
                    jobs.push((product, Want { page: true, upgrade: true, ..Want::default() }));
                }
            }
            if !jobs.is_empty() {
                let send = self.sender();
                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    rt.block_on(async move {
                        let client = crate::official::client(bnet_client_webproto::APP_USER_AGENT);
                        let mut newest = true;
                        for (product, want) in jobs {
                            let art = crate::official::fetch(&client, &product, want).await;
                            newest &= !art.offer_failed;
                            if let Some(offer) = art.offer {
                                send(Msg::Offer(product.clone(), offer));
                            }
                            if want.card {
                                send(Msg::Icon(format!("card:{product}"), art.card));
                            }
                            if want.icon
                                && let Some(svg) = art.icon
                            {
                                send(Msg::GameSvg(format!("official:{product}"), svg));
                            }
                            if want.upgrade {
                                send(Msg::Upgrade(product.clone(), art.upgrade));
                            }
                            if want.page {
                                send(Msg::Icon(format!("panel:{product}"), art.panel));
                                send(Msg::Icon(format!("logo:{product}"), art.logo));
                            }
                        }
                        if offer {
                            send(Msg::OffersAsked(newest));
                        }
                    });
                });
            }
        }
        // The news of the selected game: asked for when it is selected and again after a quarter of an hour.
        if let Some(slug) = self.selected.as_ref().and_then(|n| self.cfg.games.get(n)).map(|g| crate::news::slug(&g.product)) {
            if self.news_slug.as_deref() != Some(slug) {
                self.news_slug = Some(slug.to_string());
                self.news_items.clear();
                self.news_ok = false;
                self.news_at = None;
                self.icons.retain(|k, _| !k.starts_with("news:"));
                self.icon_requested.retain(|k| !k.starts_with("news:"));
            }
            let wait = Duration::from_secs(if self.news_ok { 15 * 60 } else { 60 });
            if !self.news_busy && self.news_at.is_none_or(|t| t.elapsed() > wait) {
                self.news_busy = true;
                self.news_at = Some(Instant::now());
                let (base, send, slug) = (self.news_home(), self.sender(), slug.to_string());
                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    rt.block_on(async move {
                        let client = crate::official::client(bnet_client_webproto::USER_AGENT);
                        let items = crate::news::fetch(&client, &base, &slug).await;
                        send(Msg::News(slug, items));
                    });
                });
            }
        }
        // The launcher's own icon is the same everywhere: title bar, window, tray, desktop entry and the AppImage.
        if self.app_icon.is_none()
            && let Some(icon) = crate::icons::bundled()
        {
            let small = icon.fit(64);
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&small.rgba, small.w, small.h);
            self.icons.insert("app".into(), slint::Image::from_rgba8(buf));
            self.app_icon_ready(icon);
        }
        for (key, exe) in wanted {
            if self.icon_requested.insert(key.clone()) {
                let send = self.sender();
                std::thread::spawn(move || {
                    send(Msg::Icon(key, crate::icons::exe_icon(&exe).map(|i| i.fit(96))));
                });
            }
        }
    }

    /// A click on "Close Game" on the game's page: closes the copy it is about.
    pub(crate) fn close_clicked(&mut self, name: &str) {
        if !self.just_switched(name)
            && let Some(account) = self.copy(name).map(|c| c.started_as.clone())
        {
            self.stop_game(name, account);
        }
    }

    /// A click on the "Close Game" beside "Play": closes the copy that something else started. The button may have come
    /// up just before, under a click that was meant for something else.
    pub(crate) fn close_outside(&mut self, name: &str) {
        if !self.just_switched(name) && self.outside(name).is_some_and(|c| c.found.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))) {
            self.stop_game(name, None);
        }
    }

    /// Notes that the main button changes with the copy started with `account`, unless the page is about another one.
    fn button_switched(&mut self, name: &str, account: &Option<String>) {
        if self.copy(name).is_some_and(|c| c.started_as == *account)
            && let Some(st) = self.states.get_mut(name)
        {
            st.switched = Some(Instant::now());
        }
    }

    /// The main button said something else just before: a click now is the second of a double click, or meant for that.
    fn just_switched(&self, name: &str) -> bool {
        self.states.get(name).and_then(|s| s.switched).is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    }

    /// Closes the copy of a game that was started with `account`, unless it is being closed or has ended.
    pub(crate) fn stop_game(&mut self, name: &str, account: Option<String>) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let Some(copy) = self.states.get_mut(name).and_then(|s| s.copies.iter_mut().find(|c| c.started_as == account && !c.stopping)) else { return };
        copy.stopping = true;
        copy.called_off.store(true, Ordering::Relaxed);
        let (send, name) = (self.sender(), name.to_string());
        std::thread::spawn(move || {
            if !launch::stop_game(&game, account.as_deref(), Duration::from_secs(8)).unwrap_or_default() {
                send(Msg::NotStopped(name, account));
            }
        });
    }

    /// A notification and a sound for a new message, unless a game is running: nobody wants a popup over a game.
    fn announce_message(&self, peer: u64, text: &str) {
        let s = &self.cfg.settings;
        if !s.notify_messages || self.in_game() {
            return;
        }
        desktop_notice(&self.chat.name(peer), text);
        if s.message_sound {
            play_message_sound();
        }
    }

    fn in_game(&self) -> bool {
        self.states.values().any(|s| !s.copies.is_empty()) || self.cfg.games.values().any(launch::game_running_for)
    }

    /// Acts on what the tray asked for and keeps its menu current. `true`: a game was to start, which the buttons have to show.
    pub(crate) fn poll_tray(&mut self) -> bool {
        let mut played = false;
        while let Ok(e) = self.tray_rx.try_recv() {
            match e {
                crate::tray::TrayEvent::Show => self.show_window(),
                // Later, as hiding can call back into the app, which is in use here.
                crate::tray::TrayEvent::Hide => {
                    let _ = self.win.upgrade_in_event_loop(|w| crate::ui::hide_window(w.window()));
                }
                crate::tray::TrayEvent::Play(name) => {
                    self.tray_play(&name);
                    played = true;
                }
                crate::tray::TrayEvent::CheckUpdates => {
                    // The answer comes in a window, so there is one to show it in.
                    self.show_window();
                    self.check_app_update(true);
                    for n in self.cfg.games.keys().cloned().collect::<Vec<_>>() {
                        self.check(&n);
                    }
                }
                crate::tray::TrayEvent::Exit => {
                    let _ = slint::quit_event_loop();
                }
            }
        }
        if let Some(t) = &self.tray {
            let favs: Vec<(String, String)> = self.cfg.settings.favorites.iter().filter_map(|n| self.cfg.games.get(n).map(|g| (n.clone(), crate::ui::game_title(self, n, &g.product)))).collect();
            let menu = (self.win.upgrade().is_some_and(|w| w.window().is_visible()), favs);
            if menu != self.tray_menu {
                t.set_menu(menu.0, menu.1.clone());
                self.tray_menu = menu;
            }
        }
        played
    }

    /// Starts a favorite game from the tray: the same thing the Play button would do.
    fn tray_play(&mut self, name: &str) {
        let Some(st) = self.states.get(name) else { return };
        if self.copy(name).is_some() || st.updating.is_some() || (matches!(st.check, Check::NotInstalled) && !self.outdated(name)) || self.folder_downloading(name) {
            return;
        }
        match self.download_kind(name) {
            Some(kind) => self.start_now(name, kind),
            None => self.play(name),
        }
    }

    pub(crate) fn show_window(&self) {
        use slint::winit_030::WinitWindowAccessor;
        if let Some(w) = self.win.upgrade() {
            let _ = w.show();
            w.window().set_minimized(false);
            w.window().with_winit_window(|ww| ww.focus_window());
        }
        // A window that started hidden had no icon to take yet.
        self.window_icon();
    }

    fn window_icon(&self) {
        use slint::winit_030::{WinitWindowAccessor, winit};
        if let (Some(w), Some(icon)) = (self.win.upgrade(), &self.app_icon)
            && let Ok(i) = winit::window::Icon::from_rgba(icon.rgba.clone(), icon.w, icon.h)
        {
            w.window().with_winit_window(|ww| ww.set_window_icon(Some(i)));
        }
    }

    /// Sets the launcher's icon on the window and the desktop entry (the tray has it from the start).
    fn app_icon_ready(&mut self, icon: crate::icons::RawIcon) {
        self.app_icon = Some(icon.clone());
        self.window_icon();
        std::thread::spawn(move || crate::desktop::install(&icon));
    }

    /// Asks for the pictures of every avatar in use that has not been asked for.
    pub(crate) fn request_avatars(&mut self) {
        let Some(tx) = &self.avatar_tx else { return };
        let shown: Vec<u32> = self.picker.as_ref().and_then(|(c, g)| c.groups.get(*g)).map(|(_, ids)| ids.clone()).unwrap_or_default();
        for id in self.chat.avatar_ids().into_iter().chain(shown) {
            if self.avatar_asked.insert(id) {
                let _ = tx.send(id);
            }
        }
    }

    /// Opens the avatar picker on the avatar list the avatar worker has fetched.
    pub(crate) fn open_picker(&mut self) {
        match crate::avatars::catalog() {
            Some(cat) => self.picker = Some((cat, 0)),
            None => self.error = Some("The list of avatars is not downloaded yet. Try again in a moment.".into()),
        }
    }

    /// Asks the service to switch to an avatar; the change is only believed once the account's own presence shows it.
    pub(crate) fn pick_avatar(&mut self, id: u32) {
        self.picker = None;
        self.chat_send(social::Command::SetAvatar { id });
        self.avatar_wait = Some((id, Instant::now() + Duration::from_secs(8)));
    }

    /// The web view follows the page the launcher is on: started when the shop, news or gifts are shown, and closed soon
    /// after they are left, so a page nobody looks at costs no memory.
    pub(crate) fn web_wanted(&mut self, want: Option<WebCtx>) {
        let Some(ctx) = want else {
            let since = *self.web_idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(2) {
                self.forget_web();
                self.web_started = false;
            }
            return;
        };
        self.web_idle_since = None;
        let url = match ctx {
            WebCtx::Shop => self.shop_url.clone().unwrap_or_else(|| self.shop_home()),
            WebCtx::News => self.news_url.clone().unwrap_or_else(|| self.news_home()),
            WebCtx::Gifts => self.gifts_url(),
        };
        if url.is_empty() {
            return;
        }
        match (&self.web, self.web_ctx) {
            (Some(w), Some(cur)) if cur != ctx => {
                w.command(format!("go {url}"));
                self.web_ctx = Some(ctx);
            }
            (None, _) => {
                // Signed in as the launcher: the page waits for the service to make its ticket.
                if self.web_ticket.is_none() && self.want_ticket(TicketFor::WebStart) {
                    return;
                }
                self.start_web(&url, ctx);
            }
            _ => {}
        }
    }

    /// Shows a shop page: now when the shop is on screen, otherwise when it next is.
    pub(crate) fn shop_go(&mut self, url: &str) {
        self.shop_url = Some(url.to_string());
        if let (Some(p), Some(WebCtx::Shop)) = (&self.web, self.web_ctx) {
            p.command(format!("go {url}"));
        }
    }

    pub(crate) fn gifts_url(&self) -> String {
        crate::gifts::host(&self.cfg.settings.region).map(|h| format!("https://{h}/?locale=en-us")).unwrap_or_default()
    }

    /// Asks the service for a login ticket for a web sign-in; it arrives as the next app login token.
    fn want_ticket(&mut self, why: TicketFor) -> bool {
        let Some(social) = self.social.as_ref().filter(|_| matches!(self.chat.link, crate::chat::Link::Online)) else { return false };
        if self.ticket_wants.contains(&why) {
            return true;
        }
        self.ticket_wants.push_back(why);
        social.send(social::Command::GameToken { title: bnet_core::bgs::program_code("App") });
        true
    }

    fn ticket_arrived(&mut self, ticket: social::Secret) {
        match self.ticket_wants.pop_front() {
            Some(TicketFor::Gifts) => {
                let (region, send) = (self.cfg.settings.region.clone(), self.sender());
                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    let r = rt.block_on(crate::gifts::count(&region, ticket.expose())).map_err(|e| format!("{e:#}"));
                    send(Msg::Gifts(r));
                });
            }
            Some(TicketFor::WebStart) => self.web_ticket = Some(ticket),
            Some(TicketFor::WebLive) => {
                if let Some(p) = &self.web {
                    p.command(format!("ticket {}", ticket.expose()));
                }
            }
            None => {}
        }
    }

    /// Asks GitHub for the newest release of the launcher.
    /// `manual`: the user asked, so the answer is shown in a window whatever it is.
    pub(crate) fn check_app_update(&mut self, manual: bool) {
        self.update_manual |= manual;
        if matches!(self.app_update, AppUpdate::Checking | AppUpdate::Downloading(..)) {
            return;
        }
        self.app_update = AppUpdate::Checking;
        let send = self.sender();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            send(Msg::AppRelease(rt.block_on(crate::selfupdate::latest()).map_err(|e| format!("{e:#}"))));
        });
    }

    /// The window about the update was closed without updating: the version on offer is not pushed again this run.
    pub(crate) fn dismiss_update(&mut self) {
        if let AppUpdate::Available(r) = &self.app_update {
            self.update_dismissed = Some(r.version.clone());
        }
    }

    /// Replaces the running AppImage with the release on offer.
    pub(crate) fn install_app_update(&mut self) {
        let (AppUpdate::Available(release), Some((dest, in_place))) = (&self.app_update, crate::selfupdate::install_destination()) else { return };
        let release = release.clone();
        self.update_saved = (!in_place).then(|| dest.clone());
        self.app_update = AppUpdate::Downloading(release.version.clone(), 0);
        let send = self.sender();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            let last = std::cell::Cell::new(0u8);
            let r = rt.block_on(crate::selfupdate::install(&release, &dest, |done, total| {
                let pct = (done * 100).checked_div(total).map_or(0, |p| p.min(100) as u8);
                if pct != last.replace(pct) {
                    send(Msg::AppProgress(pct));
                }
            }));
            send(Msg::AppInstalled(r.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Looks up the contributors once, when the About page is first shown.
    pub(crate) fn want_contributors(&mut self) {
        if std::mem::replace(&mut self.contributors_asked, true) {
            return;
        }
        let send = self.sender();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            if let Ok(names) = rt.block_on(crate::selfupdate::contributors()) {
                send(Msg::Contributors(names));
            }
        });
    }

    /// Looks at the gift inventory in the background.
    pub(crate) fn refresh_gifts(&mut self) {
        if self.gifts_busy {
            return;
        }
        if self.want_ticket(TicketFor::Gifts) {
            self.gifts_busy = true;
        }
    }

    /// Shows a news page: now when the news are on screen, otherwise when they next are.
    pub(crate) fn news_go(&mut self, url: &str) {
        self.news_url = Some(url.to_string());
        if let (Some(p), Some(WebCtx::News)) = (&self.web, self.web_ctx) {
            p.command(format!("go {url}"));
        }
    }

    /// The news site in the language of the main game's region.
    /// What the news area says while there is nothing to show in it.
    pub(crate) fn news_status(&self) -> &'static str {
        if !self.news_items.is_empty() {
            ""
        } else if self.news_busy || self.news_at.is_none() {
            "Loading the news..."
        } else {
            "The news could not be loaded."
        }
    }

    pub(crate) fn news_home(&self) -> String {
        let locale = match self.cfg.settings.region.to_lowercase().as_str() {
            "us" => "en-us",
            "kr" => "ko-kr",
            "tw" => "zh-tw",
            _ => "en-gb",
        };
        format!("https://news.blizzard.com/{locale}")
    }

    pub(crate) fn shop_home(&self) -> String {
        let region = self.cfg.settings.region.to_lowercase();
        // The sign-in is optional: the login window's cookies sign the shop in, and without them it stays open to everyone.
        format!("https://{}.shop.battle.net/api/auth/login?optLogin=true&ref=%2Fen-us", if region == "cn" { "us" } else { &region })
    }

    fn start_web(&mut self, url: &str, ctx: WebCtx) {
        let Some(helper) = login::web_helper() else { return };
        let Ok(profile) = login::web_profile() else { return };
        if self.web_started && self.web.is_none() {
            return;
        }
        let send = self.sender();
        let ticket = self.web_ticket.take();
        // On Wayland the page is drawn by the helper on the graphics card and shown on a subsurface of this window; on
        // X11 there is nothing to put it on, so its pictures come over as memory and the window draws them.
        use slint::winit_030::WinitWindowAccessor;
        let handles = self.win.upgrade().and_then(|w| w.window().with_winit_window(crate::wlweb::handles_of).flatten());
        let (presenter, support) = match handles {
            Some((display, surface)) => match crate::wlweb::Presenter::new(display, surface, {
                let weak = self.win.clone();
                Box::new(move || {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.window().request_redraw();
                        }
                    });
                })
            }) {
                Ok((p, support)) => (crate::web::Screen::Wayland(p), Some(support)),
                Err(e) => {
                    login::note_chat(&format!("could not start the web view: {e:#}"));
                    return;
                }
            },
            None => {
                let wake = self.sender();
                (crate::web::Screen::Pixels(crate::pixweb::PixelPresenter::new(Box::new(move || wake(Msg::WebFrame)))), None)
            }
        };
        let log = std::fs::File::create(login::logs_dir().join("web.log")).map_or_else(|_| std::process::Stdio::null(), std::process::Stdio::from);
        match crate::web::WebProc::spawn(&helper, url, ticket.as_ref().map(social::Secret::expose), &profile, presenter, support.as_ref(), log, move |e| send(Msg::Web(e))) {
            Ok(p) => {
                let (w, h, s) = self.web_size;
                if w > 0.0 {
                    p.command(format!("size {} {} {s}", w.round() as i32, h.round() as i32));
                }
                self.web = Some(p);
                self.web_has_ticket = ticket.is_some();
                self.web_ctx = Some(ctx);
                self.web_started = true;
            }
            Err(e) => login::note_chat(&format!("could not start the web view: {e}")),
        }
    }

    fn forget_web(&mut self) {
        // A page that is gone leaves no picture behind.
        if let Some(w) = self.win.upgrade() {
            w.global::<crate::Web>().set_has_frame(false);
        }
        self.web = None;
        self.web_ctx = None;
        self.web_shown = false;
    }

    /// Keeps the page on the page area of the window, and out of the way while something is drawn over it.
    pub(crate) fn embed_tick(&mut self, show: bool) {
        use slint::winit_030::WinitWindowAccessor;
        // A page nobody sees should not draw (a carousel would keep the graphics card busy).
        if show != self.web_shown {
            self.web_command(format!("visible {}", u8::from(show)));
        }
        self.web_shown = show;
        let (Some(p), Some(win)) = (&self.web, self.win.upgrade()) else { return };
        // A window that was hidden and shown again is a new surface.
        if let Some((_, surface)) = win.window().with_winit_window(crate::wlweb::handles_of).flatten() {
            p.presenter.set_parent(surface);
        }
        self.embed_place();
    }

    /// Puts the page on the page area. Called as soon as the area changes, so the two never disagree for a frame.
    pub(crate) fn embed_place(&mut self) {
        let (Some(p), Some(win), Some((x, y, w, h))) = (&self.web, self.win.upgrade(), self.web_geom) else { return };
        let place = crate::wlweb::Place { x: x.round() as i32, y: y.round() as i32, w: w.round().max(0.0) as u32, h: h.round().max(0.0) as u32 };
        if p.presenter.set(place, self.web_shown) {
            // The position takes effect with the window's own next frame.
            win.window().request_redraw();
        }
    }

    /// The page area got a size, in logical pixels, on a screen of `scale`.
    pub(crate) fn web_resized(&mut self, w: f32, h: f32, scale: f32) {
        let before = self.web_size;
        self.web_size = (w, h, scale);
        if let (Some(p), true, true) = (&self.web, w > 0.0 && h > 0.0, (w.round(), h.round(), scale) != (before.0.round(), before.1.round(), before.2)) {
            p.command(format!("size {} {} {scale}", w.round() as i32, h.round() as i32));
        }
    }

    pub(crate) fn web_command(&self, line: String) {
        if let Some(p) = &self.web {
            p.command(line);
        }
    }

    pub(crate) fn web_available(&self) -> bool {
        self.web.is_some() || login::web_helper().is_some()
    }

    pub(crate) fn current_web_url(&self) -> Option<String> {
        Some(self.web_url.clone()).filter(|u| u.starts_with("https://"))
    }

    /// Opens the shop in a window of its own with the saved login's cookies.
    pub(crate) fn open_shop(&self) {
        let region = &self.cfg.settings.region;
        if let Err(e) = login::open_web_window(&format!("https://{}.shop.battle.net/", if region.eq_ignore_ascii_case("cn") { "us" } else { region }), "Battle.net Shop") {
            login::note_chat(&format!("could not open the shop window: {e:#}"));
            login::open_browser(&format!("https://{}.shop.battle.net/", region.to_lowercase()));
        }
    }

    /// The bug report: system facts and the newest log lines with names, folders and tokens replaced. Returns the address
    /// that opens a new issue with a short version filled in, the whole text, and the file it was saved to.
    pub(crate) fn issue_report(&self) -> (String, String, PathBuf) {
        use bnet_core::report;
        let mut names: Vec<String> = Vec::new();
        for tag in self.chat.me.iter().chain(self.chat.friends.iter().map(|f| &f.battletag)) {
            names.extend(tag.split('#').next().map(str::to_string));
        }
        names.extend(self.chat.friends.iter().filter_map(|f| f.name.clone()));
        let facts = report::Facts::current(&self.cfg, names, Some(self.chat.own_id).filter(|i| *i != 0));
        let scrub = report::Scrubber::new(&facts);
        let system = report::system_summary(crate::selfupdate::VERSION, std::env::var_os("APPIMAGE").is_some(), &self.cfg);
        let r = report::build(&login::logs_dir(), &system, &scrub, 6500);
        let path = login::logs_dir().join("issue-report.txt");
        let _ = std::fs::write(&path, &r.full);
        (report::issue_url(crate::selfupdate::REPOSITORY, &r.body), r.full, path)
    }

    /// One of the friend options (the menu of a row or of a conversation).
    pub(crate) fn friend_action(&mut self, id: u64, action: &str) {
        match action {
            "favorite" => self.chat_send(social::Command::SetFavorite { id, on: true }),
            "unfavorite" => self.chat_send(social::Command::SetFavorite { id, on: false }),
            "realid" => self.chat_send(social::Command::RealId { id }),
            a if a.starts_with("note:") => self.chat_send(social::Command::SetNote { id, note: a["note:".len()..].trim().to_string() }),
            "remove" => {
                if self.chat.open == Some(id) {
                    self.chat.open = None;
                }
                if self.chat.popout == Some(id) {
                    self.chat.popout = None;
                }
                self.chat_send(social::Command::Remove { account: id });
                self.chat.dirty = true;
            }
            _ => {}
        }
    }

    /// Game names in sidebar order: by game, then by version.
    pub(crate) fn ordered_games(&self) -> Vec<String> {
        let mut v: Vec<&String> = self.cfg.games.keys().collect();
        let rank = |n: &String| {
            let p = &self.cfg.games[n].product;
            (bnet_core::catalog::product_order(bnet_core::catalog::family_id(p)), bnet_core::catalog::product_order(p), n.clone())
        };
        v.sort_by_key(|n| rank(n));
        v.into_iter().cloned().collect()
    }

    pub(crate) fn toggle_favorite(&mut self, name: &str) {
        let fav = &mut self.cfg.settings.favorites;
        if let Some(i) = fav.iter().position(|n| n == name) {
            fav.remove(i);
        } else if self.cfg.games.contains_key(name) {
            fav.push(name.to_string());
        }
        self.save();
    }

    /// Puts a favorite where `to` is in the strip, which lists only the games the launcher still knows.
    pub(crate) fn move_favorite(&mut self, name: &str, to: usize) {
        let games = &self.cfg.games;
        let fav = &mut self.cfg.settings.favorites;
        let shown: Vec<&String> = fav.iter().filter(|n| games.contains_key(*n)).collect();
        let (Some(from), Some(target)) = (fav.iter().position(|n| n == name), shown.get(to).and_then(|t| fav.iter().position(|n| n == *t))) else { return };
        if from == target {
            return;
        }
        let item = fav.remove(from);
        fav.insert(target, item);
        self.save();
    }

    /// The games of the library, all of them, in the order they are shown.
    pub(crate) fn library_families(&self) -> Vec<String> {
        use bnet_core::catalog::{families, family_id};
        let mut fams: Vec<String> = families().into_iter().map(String::from).collect();
        for g in self.cfg.games.values() {
            let f = family_id(&g.product);
            if !fams.iter().any(|x| x == f) {
                fams.push(f.to_string());
            }
        }
        let order = &self.cfg.settings.library_order;
        fams.sort_by_key(|f| order.iter().position(|o| o == f).unwrap_or(order.len()));
        fams
    }

    /// Puts the game of one product where the game of another is in the library, whatever is hidden between them.
    pub(crate) fn move_in_library(&mut self, product: &str, target: &str) {
        use bnet_core::catalog::family_id;
        let mut fams = self.library_families();
        let place = |p: &str| fams.iter().position(|f| f == family_id(p));
        let (Some(from), Some(to)) = (place(product), place(target)) else { return };
        if from == to {
            return;
        }
        let item = fams.remove(from);
        fams.insert(to, item);
        self.cfg.settings.library_order = fams;
        self.save();
    }

    /// Who is logged in for this game; one login covers every game.
    pub(crate) fn account(&self, name: &str) -> Option<login::Saved> {
        self.cfg.games.get(name).and_then(|g| login::account_login(g, name))
    }

    /// The chat is about to sign in: a second sign-in now would push it off. A region without a chat service never gets there.
    pub(crate) fn lookup_waits(&self) -> bool {
        use crate::chat::Link;
        match self.chat.link {
            _ if self.social_busy => true,
            Link::Connecting | Link::Verifying => true,
            Link::Offline { retrying, .. } => retrying && bnet_core::bgs::endpoint(&self.cfg.settings.region).is_ok(),
            _ => false,
        }
    }

    /// Whether the accounts of the open page are still to be looked up, and can be now. That may open a sign-in window, so
    /// not for a page the launcher opened by itself.
    pub(crate) fn lookup_due(&self) -> bool {
        let (Some(n), Some(product)) = (&self.selected, self.page_product()) else { return false };
        // A development build asks for its game account in the game, and the lookup would sign in on the live servers.
        if bnet_core::catalog::is_test_realm(&product) {
            return false;
        }
        let (tried, running) = self.states.get(n).map(|s| (s.lookup_tried, !s.copies.is_empty())).unwrap_or_default();
        !tried && !running && self.reopened.is_none() && !self.lookup_waits() && self.account(n).is_some_and(|s| s.licenses_for(&product).is_empty())
    }

    pub(crate) fn start_lookup(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let logged_in = self.account(name).is_some();
        let st = self.states.entry(name.into()).or_default();
        if st.lookup_busy || !logged_in || prefix_gone(&game, st) {
            return;
        }
        st.lookup_busy = true;
        st.lookup_tried = true;
        // A second app sign-in would push the chat connection off; ask it for the game login instead.
        let online = self.chat_makes_login(&game);
        if let (true, Ok(key)) = (online, login::launch_key(&game)) {
            let title = bnet_core::bgs::program_code(&key);
            self.token_wait.push((name.to_string(), title, Instant::now(), Wanted::Lookup));
            self.chat_send(social::Command::GameToken { title });
            return;
        }
        self.token_ready(name, Wanted::Lookup, None);
    }

    /// The chat connection made the game's login token (or did not in time): carry on with what was waiting for it.
    fn token_ready(&mut self, name: &str, wanted: Wanted, minted: Option<social::Secret>) {
        match wanted {
            Wanted::Play(account) => self.launch(name, account, minted),
            Wanted::Lookup => {
                let Some(game) = self.cfg.games.get(name).cloned() else { return };
                let send = self.sender();
                let name = name.to_string();
                std::thread::spawn(move || {
                    if let Some(t) = &minted {
                        let _ = login::store_for_lookup(&game, &name, t.expose());
                    }
                    let running = login::version_running(&game);
                    let r = login::lookup_account(&game, &name).map(|_| ()).map_err(|e| format!("{e:#}"));
                    // It is refused while a version of the game runs. By the time that ends, this game or its login may be gone.
                    if r.is_err() && (running || login::version_running(&game)) {
                        while login::version_running(&game) {
                            std::thread::sleep(Duration::from_secs(10));
                        }
                        return send(Msg::LookupAgain(name));
                    }
                    send(Msg::Lookup(name, r));
                });
            }
        }
    }

    pub(crate) fn refresh_account(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let logged_in = self.account(name).is_some();
        let st = self.states.entry(name.into()).or_default();
        if st.account_busy || st.account.is_some() || st.account_failed || !logged_in || prefix_gone(&game, st) {
            return;
        }
        st.account_busy = true;
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            send(Msg::Account(name, login::game_account(&game).map_err(|e| format!("{e:#}"))));
        });
    }

    /// Remembers the license a version of the game plays with; it is set for the game at each start.
    pub(crate) fn set_account(&mut self, name: &str, product: &str, account: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let st = self.states.entry(name.into()).or_default();
        st.account_busy = true;
        let current = st.account.clone().flatten();
        // A running copy nobody knows the account of plays with the one shown so far, not with the one picked now.
        let shown = login::account_login(&game, name).and_then(|s| s.license_for(product, current.as_deref())).unwrap_or_default();
        let same = self.states.iter_mut().filter(|(n, _)| self.cfg.games.get(*n).is_some_and(|g| g.product == product));
        same.flat_map(|(_, s)| &mut s.copies).filter(|c| c.started_as.is_some() && c.account.is_none()).for_each(|c| c.account = Some(shown.clone()));
        let send = self.sender();
        let (name, product, account) = (name.to_string(), product.to_string(), account.to_string());
        std::thread::spawn(move || {
            let r = login::set_choice(&game, &name, &product, &account).map(|_| current).map_err(|e| format!("{e:#}"));
            send(Msg::Account(name, r));
        });
    }

    pub(crate) fn drain(&mut self) -> bool {
        let mut any = false;
        // Chat did not answer in time: make the login with a sign-in of its own.
        for (name, _, _, wanted) in take_where(&mut self.token_wait, |w| w.2.elapsed() > Duration::from_secs(20)) {
            self.token_ready(&name, wanted, None);
        }
        // Now and then the launcher looks for a new version of itself.
        if self.cfg.settings.check_for_updates && Instant::now() >= self.update_due {
            self.update_due = Instant::now() + Duration::from_secs(6 * 3600);
            if matches!(self.app_update, AppUpdate::Idle | AppUpdate::Current | AppUpdate::Failed(_)) {
                self.check_app_update(false);
            }
        }
        if let Some((id, due)) = self.avatar_wait {
            if self.chat.own_avatar == Some(id) {
                self.avatar_wait = None;
            } else if Instant::now() >= due {
                self.avatar_wait = None;
                self.error = Some("Blizzard did not confirm the new avatar. If it does not change, change it in the Battle.net app.".into());
            }
        }
        if self.gifts_due.is_some_and(|t| Instant::now() >= t) {
            self.gifts_due = None;
            self.refresh_gifts();
        }
        self.chat.end_break(Instant::now());
        if self.diag_due.is_some_and(|t| Instant::now() >= t) {
            self.diag_due = None;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
            login::note_chat(&self.chat.summary(now));
        }
        // A game started outside the launcher holds back the queue too.
        if !self.cfg.queue.is_empty() && self.scan_due() && self.scan_playing() {
            any = true;
            self.pump();
        }
        // A look can hang, on a network drive for one.
        if self.running_looked.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) && self.running_look.as_ref().is_none_or(|t| t.is_finished()) {
            self.find_running();
        }
        while let Ok(m) = self.rx.try_recv() {
            any = true;
            match m {
                Msg::Running(names) => names.into_iter().for_each(|(n, a)| self.found_running(n, a)),
                Msg::ShowWindow => self.show_window(),
                Msg::Status(n, r, tags) => {
                    // Asked before the game was deleted.
                    if self.missing(&n) && self.cfg.games.get(&n).is_some_and(|g| !Install::open(&g.root).is_ok_and(|i| i.has(&g.product))) {
                        continue;
                    }
                    // Only an installed game gets here, whoever finished the install: it is no longer the launcher's to clear.
                    if self.cfg.games.get_mut(&n).and_then(|g| g.install.take()).is_some() {
                        self.save();
                    }
                    self.remember_tags(&n, &tags);
                    // Nothing is left to install, only to update.
                    if self.states.get(&n).is_none_or(|s| s.updating.is_none())
                        && let Some(p) = self.cfg.downloads.get_mut(&n).filter(|p| p.kind == DownloadKind::Install)
                    {
                        p.kind = DownloadKind::Update;
                        p.held &= p.error.take().is_none();
                    }
                    // A newer build than the one a partial was for frees it from a pause or failure.
                    if let Ok(s) = &r
                        && dl::new_build(&mut self.cfg.downloads, &n, &s.remote_version)
                    {
                        self.save();
                    }
                    let up_to_date = r.as_ref().ok().map(|s| s.up_to_date);
                    let st = self.states.entry(n.clone()).or_default();
                    let updating = st.updating.is_some();
                    st.check = match r {
                        Ok(s) => Check::Done(s),
                        Err(e) => {
                            login::note_launcher(&format!("could not check {n} for updates: {e}"));
                            Check::Failed(e)
                        }
                    };
                    let record = self.cfg.downloads.get(&n);
                    if up_to_date == Some(false) {
                        self.keep_updated(&n);
                    } else if up_to_date == Some(true) && !updating && record.is_some_and(|p| p.kind == DownloadKind::Update) {
                        dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, &n);
                        self.save();
                        self.pump();
                    }
                }
                Msg::Progress(n, d, t, bd, bt, flow) => {
                    if bt > 0
                        && let Some(p) = self.cfg.downloads.get_mut(&n)
                    {
                        let percent = |p: &bnet_core::config::Partial| p.done.saturating_mul(100) / p.full.max(1);
                        let before = (p.full, percent(p));
                        (p.full, p.done) = dl::overall(p.full, bt, bd);
                        // Written at every percent, so the figure lasts across restarts; ticks are not.
                        if (p.full, percent(p)) != before {
                            self.save();
                        }
                    }
                    let st = self.states.entry(n).or_default();
                    st.progress = Some((d, t, bd, bt));
                    st.flow = flow;
                    if bt > 0 || flow.files_left > 0 {
                        let now = Instant::now();
                        st.samples.push_back((now, flow.received, flow.written));
                        // Long enough to even out the pauses in which the disk is flushed.
                        // shortcut: a speed limit below about 1 MB/s still shows in steps, reserve smaller pieces if that matters.
                        while st.samples.front().is_some_and(|(t0, ..)| now.duration_since(*t0) > Duration::from_secs(30)) {
                            st.samples.pop_front();
                        }
                    }
                }
                Msg::ClearFailed(e) => self.error = Some(e),
                Msg::New(n, names) => {
                    // One that is being cancelled may still make some.
                    let clear = self.states.get_mut(&n).and_then(|s| s.clear.as_mut()).map(|(g, _)| g);
                    if let Some(c) = clear.or(self.cfg.games.get_mut(&n)).and_then(|g| g.install.as_mut()) {
                        c.own.extend(names);
                        self.save();
                    }
                }
                // A download that started meanwhile checks it at its end.
                Msg::Relisted(n) => {
                    if self.states.get(&n).is_none_or(|s| s.updating.is_none()) {
                        self.check(&n);
                    }
                }
                Msg::Executable(n, info) => {
                    if let Some(g) = self.cfg.games.get_mut(&n).filter(|g| g.exe.is_none()) {
                        let settings = self.cfg.game_settings.get_mut(bnet_core::catalog::family_id(&g.product));
                        if bnet_core::import::set_exe(g, settings, &info) {
                            self.gs_changed.set(true);
                            self.save();
                        }
                    }
                }
                Msg::UpdateDone(n, r) => {
                    self.forget_modify();
                    let folder = self.download_folder(&n);
                    let st = self.states.entry(n.clone()).or_default();
                    // The install was cancelled for good. It counts as stopping until its folder is gone.
                    if let Some((game, prefix)) = st.clear.take() {
                        let send = self.sender();
                        let own = self.own_entries("", &game, self.busy_beside(&n, &game));
                        self.hand_over(&game, &own);
                        let (root, product) = (game.root, game.product);
                        // A game added meanwhile may use the prefix.
                        let prefix = prefix.filter(|p| !self.shared_prefix(p, "", &product));
                        std::thread::spawn(move || {
                            let failed = |dir: &Path, e: std::io::Error| send(Msg::ClearFailed(explain(&format!("Not everything in {} could be deleted", dir.display()), &e.to_string())));
                            if let Err(e) = dl::clear(&root, &own) {
                                failed(&root, e);
                            } else if let Some(p) = prefix
                                && let Err(e) = dl::clear_prefix(&p)
                            {
                                failed(&p, e);
                            }
                            send(Msg::UpdateDone(n, Err("cancelled".into())));
                        });
                        continue;
                    }
                    st.updating = None;
                    st.progress = None;
                    st.started = None;
                    st.switched = Some(Instant::now());
                    st.cancelling = false;
                    st.download_folder = None;
                    let delete = st.delete.take();
                    let stopped = matches!(&r, Err(e) if e == "cancelled");
                    let unfinished = r.is_err();
                    // One that was stopped and is still marked was started again before it ended.
                    if !stopped {
                        self.forced.retain(|f| *f != n);
                    }
                    if r.is_ok()
                        && let Some(g) = self.cfg.games.get_mut(&n)
                    {
                        g.modify = None;
                    }
                    let (q, d) = (&mut self.cfg.queue, &mut self.cfg.downloads);
                    let kind = d.get(&n).map(|p| p.kind);
                    // A version is deleted once its own files are gone, even if the data it shared is not: that could not
                    // be deleted, or the user stopped it. Stopped for another download, it goes on later.
                    let deleted = match &r {
                        Ok(()) => true,
                        Err(e) if e == "cancelled" && !d.get(&n).is_some_and(|p| p.held) => false,
                        Err(_) => self.cfg.games.get(&n).is_some_and(|g| Install::open(&g.root).is_ok_and(|i| !i.has(&g.product))),
                    };
                    match r {
                        r if deleted && let Some(DownloadKind::Delete { prefix, .. }) = kind => {
                            // Told to stop: what is not deleted yet stays.
                            let prefix = prefix && !d.get(&n).is_some_and(|p| p.held);
                            dl::finished(q, d, &n);
                            let prefix = self.own_prefix(&n).filter(|_| prefix);
                            // It stays in the launcher, to be installed again.
                            let st = self.states.entry(n.clone()).or_default();
                            (st.check, st.files, st.unlisted) = (Check::NotInstalled, false, false);
                            self.unused_ask.retain(|(u, _)| *u != n);
                            if let Err(e) = r
                                && e != "cancelled"
                            {
                                self.error = Some(format!("The game is deleted, but not the data it shared with its other versions: {e}"));
                            }
                            if let Some(p) = prefix {
                                let send = self.sender();
                                std::thread::spawn(move || {
                                    if p.exists()
                                        && let Err(e) = dl::clear_prefix(&p)
                                    {
                                        send(Msg::ClearFailed(explain(&format!("Not everything in {} could be deleted", p.display()), &e.to_string())));
                                    }
                                });
                            }
                        }
                        Ok(()) => {
                            dl::finished(q, d, &n);
                            if matches!(kind, Some(DownloadKind::Update | DownloadKind::Repair)) {
                                self.look_for_unused(&n, false);
                            }
                        }
                        // Not kept like a paused download: starting that again would delete the game without asking.
                        Err(e) if e == "cancelled" && d.get(&n).is_some_and(|p| p.stopped_deletion()) => {
                            dl::finished(q, d, &n);
                            // A repair needs the game's data folder, which goes with the last version.
                            let last = matches!(kind, Some(DownloadKind::Delete { last: true, .. }));
                            self.error = Some(format!("The deletion was stopped. If something is gone already, {}.", if last { "delete the game again, then you can install it anew" } else { "repair the game or delete it again" }));
                        }
                        // Paused (already held), or stopped for another download or a game: it stays where it is.
                        Err(e) if e == "cancelled" => {}
                        // Nothing to resume: the next update asks again.
                        Err(e) if kind == Some(DownloadKind::Clean) => {
                            dl::finished(q, d, &n);
                            self.error = Some(format!("The unused data could not be deleted: {e}"));
                        }
                        Err(e) if matches!(kind, Some(DownloadKind::Delete { .. })) => {
                            dl::finished(q, d, &n);
                            self.error = Some(format!("The game was not deleted, or not completely: {e}"));
                        }
                        Err(e) => {
                            login::note_launcher(&format!("the download of {n} failed: {e}"));
                            dl::hold(q, d, &n, Some(e));
                        }
                    }
                    self.save();
                    let before = self.states.get_mut(&n).filter(|_| unfinished).map(|s| std::mem::take(&mut s.check));
                    self.check(&n);
                    // Paused or failed, it can still not be played: until the check answers, what the last one said holds.
                    if let Some((s, check)) = self.states.get_mut(&n).zip(before) {
                        s.check = check;
                    }
                    self.prepare_modify();
                    if let Some((mut kind, asked)) = delete {
                        if let DownloadKind::Delete { prefix, .. } = &mut kind {
                            *prefix &= self.cfg.games.get(&n).is_some_and(|g| g.prefix == asked);
                        }
                        self.start_now(&n, kind);
                    }
                    self.pump();
                    // While it had the folder, no other version there could be listed again.
                    if !self.states.iter().any(|(o, s)| s.updating.is_some() && self.download_folder(o) == folder) {
                        let waiting: Vec<String> = self.cfg.games.keys().filter(|o| **o != n && self.outdated(o) && self.download_folder(o) == folder).cloned().collect();
                        for o in waiting {
                            self.check(&o);
                            // Until the check answers it cannot be played.
                            self.states.entry(o).or_default().check = Check::NotInstalled;
                        }
                    }
                }
                Msg::Unused(n, found, asked) => {
                    // Versions in one folder share their data, so it is one question.
                    let folder = self.download_folder(&n);
                    let (here, mut asks): (Vec<_>, Vec<_>) = std::mem::take(&mut self.unused_ask).into_iter().partition(|(a, _)| self.download_folder(a) == folder);
                    let waits = here.iter().any(|(_, bytes)| bytes.is_none());
                    match found {
                        // The user closed the dialog before the answer came.
                        _ if asked && !waits => asks.extend(here),
                        Ok(found) if (found.0 > 0 || waits) && self.may_clean(&n) => asks.insert(if waits { 0 } else { asks.len() }, (n, Some(found))),
                        Err(e) if waits => self.error = Some(format!("The disk space cannot be freed: {e}")),
                        Err(_) => asks.extend(here),
                        Ok(_) => {}
                    }
                    self.unused_ask = asks;
                }
                Msg::Waits(n, account) => {
                    self.button_switched(&n, &account);
                    self.states.entry(n).or_default().copies.iter_mut().filter(|c| c.started_as == account).for_each(|c| c.behind = true);
                }
                Msg::Started(n, account) => {
                    // Closed too late to call it off: it can be closed once it runs.
                    let copies = &mut self.states.entry(n).or_default().copies;
                    copies.iter_mut().filter(|c| c.started_as == account).for_each(|c| (c.waiting, c.behind, c.stopping) = (false, false, false));
                    match self.cfg.settings.after_launch {
                        AfterLaunch::Keep => {}
                        AfterLaunch::Minimize => {
                            if let Some(w) = self.win.upgrade() {
                                slint::ComponentHandle::window(&w).set_minimized(true);
                            }
                        }
                        // Not while another start waits: it would never be made.
                        AfterLaunch::Close if self.states.values().flat_map(|s| &s.copies).any(|c| c.waiting) => {}
                        AfterLaunch::Close => {
                            let _ = slint::quit_event_loop();
                        }
                    }
                }
                Msg::LoginDone(n, r) => match r {
                    // The account's own login: no game is involved.
                    Ok(()) if n.is_empty() => {
                        self.login = None;
                        self.forget_owned();
                        self.start_social();
                        self.chat.dirty = true;
                    }
                    Ok(()) => {
                        self.login = None;
                        if let Some(g) = self.cfg.games.get_mut(&n) {
                            g.launcher_login = true;
                        }
                        self.save();
                        let st = self.states.entry(n.clone()).or_default();
                        st.account = None;
                        st.account_failed = false;
                        st.lookup_tried = false;
                        self.start_lookup(&n);
                        self.refresh_account(&n);
                        if self.account(&n).is_some() {
                            // Without chat nobody knows whose login this is: what the account owns is asked again.
                            if !matches!(self.chat.link, crate::chat::Link::Online) {
                                self.forget_owned();
                            }
                            self.start_social();
                        } else {
                            // Logged out: one login covers chat too.
                            self.drop_social();
                        }
                        self.chat.dirty = true;
                    }
                    Err(e) => {
                        let e = explain("Logging in or out did not work", &e);
                        if let Some(f) = &mut self.login {
                            f.busy = false;
                            f.error = Some(e);
                        } else {
                            self.error = Some(e);
                        }
                    }
                },
                Msg::WindowFailed(e) => {
                    let e = explain("The login window did not work, so the page opens in your browser", &e);
                    // Without `window` the user has gone on in the browser already.
                    if let Some(f) = self.login.as_mut().filter(|f| f.window) {
                        f.window = false;
                        f.error = Some(e);
                        login::open_browser(&f.url);
                    }
                }
                Msg::WindowClosed => self.login = self.login.take().filter(|f| !f.window),
                Msg::Account(n, r) => {
                    let st = self.states.entry(n).or_default();
                    st.account_busy = false;
                    match r {
                        Ok(a) => {
                            st.account = Some(a);
                            st.account_failed = false;
                        }
                        Err(e) => {
                            st.account_failed = true;
                            self.error = Some(explain("The game's login could not be checked", &e));
                        }
                    }
                }
                Msg::Web(e) => match e {
                    crate::web::WebEvent::Ignored => {}
                    crate::web::WebEvent::Log(l) => login::note_chat(&format!("web view: {l}")),
                    crate::web::WebEvent::Cursor(c) => self.web_cursor = cursor_code(&c),
                    crate::web::WebEvent::Url(u) => {
                        match self.web_ctx {
                            Some(WebCtx::Shop) => self.shop_url = Some(u.clone()).filter(|u| u.contains("shop.battle.net")),
                            Some(WebCtx::News) => self.news_url = Some(u.clone()).filter(|u| u.starts_with("https://news.blizzard.com/")),
                            Some(WebCtx::Gifts) | None => {}
                        }
                        self.web_url = u;
                    }
                    crate::web::WebEvent::TicketNeeded => {
                        self.want_ticket(TicketFor::WebLive);
                    }
                    crate::web::WebEvent::Loading(l) => self.web_loading = l,
                    crate::web::WebEvent::Nav { back, forward } => self.web_nav = (back, forward),
                    crate::web::WebEvent::Exited => self.forget_web(),
                },
                Msg::Avatar(id, img) => {
                    if let Some(img) = img {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        self.avatar_images.insert(id, slint::Image::from_rgba8(buf));
                        self.chat.dirty = true;
                    }
                }
                Msg::Upgrade(product, up) => match up {
                    Some(up) => {
                        self.upgrades.insert(product, up);
                    }
                    None => {
                        self.upgrades.remove(&product);
                    }
                },
                Msg::OffersAsked(newest) => self.offers_due = Instant::now() + crate::official::good_for(newest),
                Msg::Offer(family, offer) => {
                    self.offers.insert(family, offer);
                    self.mark_owned();
                }
                Msg::WebFrame => {
                    if let (Some(crate::web::Screen::Pixels(p)), Some(w)) = (self.web.as_ref().map(|w| &w.presenter), self.win.upgrade())
                        && let Some(img) = p.take()
                    {
                        let web = w.global::<crate::Web>();
                        web.set_frame(slint::Image::from_rgba8(img));
                        web.set_has_frame(true);
                    }
                }
                Msg::AppRelease(r) => {
                    self.app_update = match r {
                        Ok(Some(rel)) if crate::selfupdate::newer(&rel.version, crate::selfupdate::VERSION) => AppUpdate::Available(rel),
                        Ok(_) => AppUpdate::Current,
                        Err(e) => AppUpdate::Failed(explain("Could not check for updates", &e)),
                    };
                    let manual = std::mem::take(&mut self.update_manual);
                    match &self.app_update {
                        // Offered unless it was turned down already; a check the user asked for always says something.
                        AppUpdate::Available(rel) if manual || self.update_dismissed.as_deref() != Some(rel.version.as_str()) => {
                            self.update_popup = true;
                            let shown = self.win.upgrade().is_some_and(|w| w.window().is_visible() && !w.window().is_minimized());
                            if !shown {
                                desktop_notice("Battle.net update available", &format!("Version {} is available (you have {}). Open the launcher to update.", rel.version, crate::selfupdate::VERSION));
                            }
                        }
                        AppUpdate::Current | AppUpdate::Failed(_) if manual => self.update_popup = true,
                        _ => {}
                    }
                }
                Msg::AppProgress(p) => {
                    if let AppUpdate::Downloading(_, d) = &mut self.app_update {
                        *d = p;
                    }
                }
                Msg::AppInstalled(r) => {
                    let version = if let AppUpdate::Downloading(v, _) = &self.app_update { v.clone() } else { String::new() };
                    self.app_update = match r {
                        Ok(()) => AppUpdate::Installed(version),
                        Err(e) => AppUpdate::Failed(explain("The update failed", &e)),
                    };
                }
                Msg::Contributors(names) => self.contributors = names,
                Msg::Gifts(r) => {
                    self.gifts_busy = false;
                    self.gifts_due = Some(Instant::now() + Duration::from_secs(600));
                    match r {
                        Ok(n) => {
                            if self.gifts != Some(n) {
                                login::note_chat(&format!("gifts: {n} waiting"));
                            }
                            self.gifts = Some(n);
                        }
                        Err(e) => login::note_chat(&format!("gifts: {e}")),
                    }
                }
                Msg::GameSvg(key, svg) => {
                    if let Ok(image) = slint::Image::load_from_svg_data(&svg) {
                        self.icons.insert(key, image);
                        self.chat.dirty = true;
                    }
                }
                Msg::Icon(key, img) => {
                    if let Some(img) = img {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        self.icons.insert(key, slint::Image::from_rgba8(buf));
                    }
                }
                Msg::LookupAgain(n) => {
                    // The open page asks again if it still needs to.
                    if let Some(st) = self.states.get_mut(&n) {
                        (st.lookup_busy, st.lookup_tried) = (false, false);
                    }
                }
                Msg::Lookup(n, r) => {
                    let st = self.states.entry(n).or_default();
                    st.lookup_busy = false;
                    if let Err(e) = r {
                        self.error = Some(explain("The game accounts could not be looked up", &e));
                    }
                }
                Msg::News(slug, items) => {
                    self.news_busy = false;
                    if self.news_slug.as_deref() == Some(slug.as_str()) {
                        self.news_ok = items.is_some();
                        let items = items.unwrap_or_default();
                        // The carousel's pictures are big, the others small.
                        let jobs: Vec<(String, String, u32)> = items
                            .iter()
                            .enumerate()
                            .filter(|(_, i)| !i.thumb.is_empty())
                            .map(|(n, i)| if n < 3 { (format!("news:{}:big", i.id), i.thumb.clone(), 960) } else { (format!("news:{}", i.id), i.thumb.clone(), 400) })
                            .filter(|(key, _, _)| self.icon_requested.insert(key.clone()))
                            .collect();
                        self.news_items = items;
                        if !jobs.is_empty() {
                            let send = self.sender();
                            std::thread::spawn(move || {
                                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                                rt.block_on(async move {
                                    crate::news::prune();
                                    let client = crate::official::client(bnet_client_webproto::USER_AGENT);
                                    for (key, url, width) in jobs {
                                        send(Msg::Icon(key, crate::news::thumb(&client, &url, width).await));
                                    }
                                });
                            });
                        }
                    }
                }
                Msg::Builds(n, region, old, new) => {
                    // One for the region set before can come after that for the new one.
                    if self.cfg.games.get(&n).is_some_and(|g| g.region == region)
                        && let Some(st) = self.states.get_mut(&n)
                    {
                        st.builds = Some((region, old, new));
                    }
                }
                Msg::NotInstalled(n, files, unlisted) => {
                    // A program that turns up later comes from elsewhere, unless the folder's drive is only missing.
                    if unlisted.is_none()
                        && self.states.get(&n).is_none_or(|s| s.updating.is_none())
                        && let Some(g) = self.cfg.games.get_mut(&n).filter(|g| !dl::is_empty(&g.root))
                        && let Some(c) = g.install.as_mut().filter(|c| c.cancelled)
                    {
                        c.cancelled = false;
                        self.save();
                    }
                    let waiting = unlisted.filter(|_| !self.cfg.games.get(&n).is_some_and(|g| dl::begun(g, self.cfg.downloads.get(&n))));
                    let unlisted = waiting.is_some();
                    self.remember_tags(&n, waiting.as_deref().unwrap_or_default());
                    let failed = |a: &Self| a.cfg.downloads.get(&n).is_some_and(|p| p.error.is_some());
                    let had_failed = failed(self);
                    // While its download still runs, that would report its own end over this. It checks again after that.
                    if self.states.get(&n).is_none_or(|s| s.updating.is_none())
                        && let Some(g) = self.cfg.games.get_mut(&n)
                        && dl::not_installed(g, self.cfg.downloads.get_mut(&n), unlisted)
                    {
                        self.save();
                    }
                    let retry = had_failed && !failed(self);
                    let st = self.states.entry(n.clone()).or_default();
                    (st.check, st.files, st.unlisted, st.builds) = (Check::NotInstalled, files, unlisted, None);
                    let idle = st.updating.is_none();
                    // It failed for the missing entry, which an install does not need.
                    if retry && !self.unavailable(&n) {
                        self.enqueue(&n, DownloadKind::Install);
                    }
                    if idle && !unlisted && self.cfg.games.get(&n).zip(self.cfg.downloads.get(&n)).is_some_and(|(g, p)| dl::outlived(g, p)) {
                        dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, &n);
                        self.save();
                        self.pump();
                    }
                }
                Msg::ModifyInfo(name, r) => {
                    if let Some(f) = self.modify.as_mut().filter(|f| f.name == name && (f.content.is_none() || f.counting))
                        && let Some(g) = self.cfg.games.get(&name)
                    {
                        match r {
                            Ok(content) => {
                                if f.unchanged {
                                    self.modify_known.insert((g.root.clone(), g.product.clone(), g.region.clone()), content.clone());
                                }
                                // What was ticked meanwhile stays.
                                if std::mem::take(&mut f.counting) {
                                    f.content = Some(content);
                                } else {
                                    f.fill(content, g);
                                }
                            }
                            Err(e) => f.error = Some(explain("The game's details could not be read", &e)),
                        }
                    }
                }
                Msg::InstallSizes(product, r) => {
                    if let Some(f) = self.add.as_mut().filter(|f| f.product == product) {
                        (f.sizes, f.sizes_busy) = (r, false);
                        f.sizes_applied.set(false);
                    }
                }
                Msg::FreeSpace(dir, free) => {
                    if let Some(f) = self.add.as_mut() {
                        f.free = (dir, free);
                        f.free_busy.set(false);
                        f.sizes_applied.set(false);
                    }
                }
                Msg::InstallInfo(product, r) => {
                    if let Some(f) = self.add.as_mut().filter(|f| f.product == product) {
                        match r {
                            Ok((info, tags)) => (f.info, f.tags) = (Some(info), tags),
                            Err(e) => self.error = Some(explain("The game's details could not be read", &e)),
                        }
                        f.info_busy = false;
                    }
                }
                Msg::SocialCreds(run, r) => {
                    self.social_busy = false;
                    match r {
                        _ if run != self.social_run => self.start_social(),
                        Ok(c) => {
                            let send = self.sender();
                            self.social = Some(Social::start(c, move |e| send(Msg::Social(run, e))));
                        }
                        Err(e) => {
                            login::note_chat(&format!("offline: {e}"));
                            self.chat.link = crate::chat::Link::Offline { reason: e, retrying: false };
                        }
                    }
                    self.chat.dirty = true;
                }
                Msg::Social(run, _) if run != self.social_run => {}
                Msg::Social(_, e) => {
                    // A refused login ends the connection for good; drop it so the button can start a new one.
                    if matches!(e, social::Event::Offline { retrying: false, .. }) {
                        self.social = None;
                    }
                    if matches!(e, social::Event::Offline { .. }) {
                        self.ticket_wants.clear();
                        self.gifts_busy = false;
                    }
                    if let social::Event::Failed(m) = &e {
                        self.error = Some(problem::chat(m));
                    }
                    if let social::Event::SavedLogin(t) = &e {
                        login::save_chat_token(&self.cfg.settings.region, t.expose());
                    }
                    // An app login signs in to a web page; a game login starts the game waiting for it.
                    if let social::Event::GameToken { title, token } = &e {
                        if *title == bnet_core::bgs::program_code("App") {
                            if let Ok(t) = token {
                                self.ticket_arrived(t.clone());
                            } else if self.ticket_wants.pop_front() == Some(TicketFor::Gifts) {
                                self.gifts_busy = false;
                            }
                        } else {
                            // A token is good for one sign-in, so only for the one that waits longest.
                            if let Some(i) = self.token_wait.iter().position(|w| w.1 == *title) {
                                let (name, _, _, wanted) = self.token_wait.remove(i);
                                self.token_ready(&name, wanted, token.as_ref().ok().cloned());
                            }
                        }
                    }
                    if matches!(e, social::Event::Online { .. }) {
                        self.diag_due = Some(Instant::now() + Duration::from_secs(25));
                        self.gifts_due = Some(Instant::now() + Duration::from_secs(2));
                        self.chat_send(social::Command::Possessions);
                        // A page opened before the sign-in was possible starts again, now signed in.
                        if self.web.is_some() && !self.web_has_ticket {
                            self.forget_web();
                            self.web_started = false;
                        }
                    }
                    if let social::Event::AccountStatus { id, status } = &e {
                        if let Err(m) = status {
                            login::note_chat(&format!("account status of {id}: {m}"));
                        }
                        self.account_status.insert(*id, status.clone());
                    }
                    if let social::Event::Possessions(p) = &e {
                        match p {
                            Ok(p) => {
                                self.possessions = Some(p.clone());
                                self.mark_owned();
                                login::note_chat(&format!("the account has {} licenses and {} games with accounts; not in the library: {}", p.licenses.len(), p.programs.len(), self.cfg.settings.not_owned.iter().cloned().collect::<Vec<_>>().join(" ")));
                            }
                            Err(m) => login::note_chat(&format!("the account's games are unknown: {m}")),
                        }
                    }
                    chat_log(&e);
                    if let social::Event::Whisper(m) = &e
                        && m.from != self.chat.own_id
                        && !self.chat.is_open(m.peer)
                    {
                        self.announce_message(m.peer, &m.text);
                    }
                    for c in self.chat.apply(e) {
                        self.chat_send(c);
                    }
                }
                // It can be closed once it runs.
                Msg::NotStopped(n, account) => {
                    // One that still waits is called off and about to go.
                    let copies = &mut self.states.entry(n).or_default().copies;
                    copies.iter_mut().filter(|c| c.started_as == account && !c.waiting).for_each(|c| c.stopping = false);
                }
                Msg::Exited(n, account, r) => {
                    self.button_switched(&n, &account);
                    self.states.entry(n).or_default().copies.retain(|c| c.started_as != account);
                    if let Err(e) = r {
                        self.error = Some(explain("The game could not be started", &e));
                    }
                    // Its folder, or every download with "pause while playing", may go on.
                    self.scan_playing();
                    self.pump();
                }
            }
        }
        any
    }

    /// Logs in. With no game of that name (or none at all) it is the account's login alone, which needs no game.
    pub(crate) fn open_login(&mut self, name: &str) {
        let game = self.cfg.games.get(name).cloned();
        let name = if game.is_some() { name } else { "" };
        let region = game.as_ref().map_or_else(|| self.cfg.settings.region.clone(), |g| g.region.clone());
        let url = login::app_login_url(&region);
        let helper = login::webview_helper();
        login::note_launcher(&format!("login for {}: {}", if game.is_some() { name } else { "the account" }, helper.as_ref().map_or("window helper not found, using the browser".into(), |h| format!("window helper {}", h.display()))));
        let window = helper.is_some();
        self.login = Some(LoginForm { name: name.into(), url: url.clone(), error: None, busy: false, window });
        if window {
            let send = self.sender();
            let name = name.to_string();
            std::thread::spawn(move || match login::web_login(&url) {
                Ok(token) => send(Msg::LoginDone(name.clone(), finish_login(game.as_ref(), &name, &token))),
                Err(e) if e.is::<login::WindowClosed>() => send(Msg::WindowClosed),
                Err(e) => send(Msg::WindowFailed(format!("{e:#}"))),
            });
        } else {
            login::open_browser(&url);
        }
    }

    pub(crate) fn logout(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else {
            // No game: forget the app login itself.
            login::clear_app_login();
            self.drop_social();
            return;
        };
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = login::clear_login(&game, &name).map_err(|e| format!("{e:#}"));
            send(Msg::LoginDone(name, r.map(|_| ())));
        });
    }

    // ---------- dialogs ----------

    pub(crate) fn login_save(&mut self, paste: String) {
        let Some(form) = &mut self.login else { return };
        form.busy = true;
        form.error = None;
        let name = form.name.clone();
        let game = self.cfg.games.get(&name).cloned();
        let send = self.sender();
        std::thread::spawn(move || send(Msg::LoginDone(name.clone(), finish_login(game.as_ref(), &name, &paste))));
    }

    pub(crate) fn login_use_browser(&mut self) {
        if let Some(f) = &mut self.login {
            f.window = false;
            login::open_browser(&f.url);
        }
    }

    pub(crate) fn add_open(&mut self) {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let mut log = |l: String| login::note_import(&l);
        log("the add dialog opened: looking for installs and for games in Faugus and Lutris".into());
        let found = bnet_core::import::discover_with(&home, &mut log);
        let imports: Vec<_> = found.into_iter().filter(|i| !self.fully_added(&i.root) || i.missing.iter().any(|r| !self.has_game(&i.root, &r.product))).collect();
        log(format!("import: {} offered (the rest are in the list already)", imports.len()));
        let detected = find_installs_with(&mut log);
        let faugus = bnet_core::install::faugus_battlenet_prefix_with(&home, &mut log);
        self.add = Some(AddForm { product: "wow".into(), region: self.cfg.settings.region.clone(), detected, faugus, imports, ..Default::default() });
    }

    /// Every version in the install folder is in the list already.
    fn fully_added(&self, root: &Path) -> bool {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let products = bnet_core::install::products_of(&root);
        !products.is_empty() && products.iter().all(|p| self.has_game(&root, p))
    }

    fn has_game(&self, root: &Path, product: &str) -> bool {
        self.cfg.games.values().any(|g| g.product == product && g.root.canonicalize().unwrap_or_else(|_| g.root.clone()) == root)
    }

    /// Adds every version found in the install folders, each as a game of its own, in `region` and `prefix` (without one, a new
    /// one). `from` is the other launcher they come from: its prefix and settings are taken. Returns the names added.
    pub(crate) fn add_folder(&mut self, found: &[bnet_core::install::Found], prefix: Option<&Path>, region: &str, from: Option<&bnet_core::import::Imported>) -> Vec<String> {
        let mut added = Vec::new();
        let mut kinds = found.iter().flat_map(|f| &f.products).map(|p| bnet_core::catalog::family_id(p));
        let first = kinds.next();
        let several = kinds.any(|k| Some(k) != first);
        for f in found {
            let root = f.root.canonicalize().unwrap_or_else(|_| f.root.clone());
            if let Err(e) = Install::open(&root) {
                login::note_import(&format!("add: could not read the install in {}: {e:#}", root.display()));
                continue;
            }
            for product in &f.products {
                if self.has_game(&root, product) {
                    login::note_import(&format!("add: {product} in {} is in the list already", root.display()));
                    continue;
                }
                let (prefix, why) = if from.is_none() {
                    let chosen = self.cfg.version_prefix(product).or_else(|| prefix.map(Path::to_path_buf));
                    // With several games the dialog can't offer each the one it had.
                    let kept = || self.cfg.kept_prefix(product).filter(|_| several);
                    (chosen.or_else(kept).unwrap_or_else(|| self.cfg.new_prefix(product)), "chosen in the dialog, or that of another version of it")
                } else if let Some(p) = from.and_then(|i| i.prefix.clone()) {
                    (p, "the prefix it had in the other launcher")
                } else if let Some(p) = bnet_core::install::prefix_of(&root) {
                    (p, "the prefix the install sits in")
                } else if let Some(p) = self.cfg.default_prefix(product) {
                    (p, "that of another version of it, the one set for new games, or the one it had before")
                } else {
                    (self.cfg.new_prefix(product), "a new one, or that of another version of it")
                };
                self.cfg.follow_prefix(product, &prefix);
                let _ = std::fs::create_dir_all(&prefix);
                let family = bnet_core::catalog::family_id(product).to_string();
                let first_of_kind = !self.cfg.games.values().any(|g| bnet_core::catalog::family_id(&g.product) == family);
                let name = self.free_name(&Self::game_name(product));
                self.cfg.games.insert(
                    name.clone(),
                    Game { product: product.clone(), root: root.clone(), region: region.into(), prefix: Some(prefix.clone()), runtime: None, launcher: Launcher::Proton, launcher_login: product.starts_with("wow"), launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None },
                );
                self.cfg.apply_settings();
                login::note_import(&format!(
                    "add: {product} as \"{name}\", install {}, region {region}, prefix {} ({why}){}",
                    root.display(),
                    prefix.display(),
                    from.map_or(String::new(), |i| format!(", imported from {} (\"{}\"{})", i.source.name(), i.title, if first_of_kind { ", its settings are taken" } else { "" })),
                ));
                if let (true, Some(i)) = (first_of_kind, from) {
                    let mut s = self.cfg.settings_of(&family);
                    s.region = region.into();
                    s.prefix = Some(prefix);
                    s.runtime = i.runner.as_deref().and_then(bnet_proton::find_runtime).map(|r| r.name).or(s.runtime);
                    s.env.extend(i.env.clone());
                    if !i.args.is_empty() {
                        s.args = i.args.clone();
                    }
                    self.cfg.set_settings(&family, s);
                }
                added.push(name);
            }
        }
        if let Some(first) = added.first() {
            self.selected = Some(first.clone());
            bnet_core::import::fill_from_client(&mut self.cfg);
            self.save();
            self.mark_owned();
            for n in added.clone() {
                self.check(&n);
            }
        }
        added
    }

    /// The name a game gets in the list: "wow" for retail, "wow-forever" for the other WoWs, else the game's own name.
    fn game_name(product: &str) -> String {
        use bnet_core::catalog::{display_name, product_label, slug};
        match product {
            "wow" => "wow".into(),
            p if p.starts_with("wow") => format!("wow-{}", slug(&product_label(p))),
            p => slug(display_name(p)),
        }
    }

    fn free_name(&self, base: &str) -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while self.cfg.games.contains_key(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        name
    }

    /// "Add all versions" of the existing-install form: every version in the folder, or in the folders below it.
    pub(crate) fn add_all(&mut self, f: &AddForm) -> bool {
        let root = typed_path(&f.root);
        let found = bnet_core::install::scan_folder(&root);
        login::note_import(&format!("add all: {} holds {} installs ({})", f.root.trim(), found.len(), found.iter().map(|i| i.products.join(" ")).collect::<Vec<_>>().join("; ")));
        if found.is_empty() {
            self.error = Some(format!("No Blizzard game was found in {}.", f.root.trim()));
            return false;
        }
        let prefix = Some(typed_path(&f.prefix)).filter(|p| !p.as_os_str().is_empty());
        if self.add_folder(&found, prefix.as_deref(), &f.region, None).is_empty() {
            self.error = Some("Everything in this folder is in your library already.".into());
            return false;
        }
        true
    }

    /// Adds one install found in another launcher, with the settings it ran with there.
    pub(crate) fn import_one(&mut self, index: usize) -> bool {
        let Some(mut item) = self.add.as_ref().and_then(|f| f.imports.get(index)).cloned() else { return false };
        // A version that is set up here is brought up to date by an install, which an old entry would stop.
        let root = item.root.canonicalize().unwrap_or_else(|_| item.root.clone());
        item.missing.retain(|r| !self.has_game(&root, &r.product));
        if !item.missing.is_empty() {
            let products = item.missing.iter().map(|r| r.product.as_str()).collect::<Vec<_>>().join(" ");
            match bnet_core::import::restore_rows(&item) {
                Ok(()) => login::note_import(&format!("import: put {products} back into {}/.build.info, from the official client's product list", item.root.display())),
                Err(e) => login::note_import(&format!("import: could not put {products} back into {}/.build.info: {e:#}", item.root.display())),
            }
        }
        let found = bnet_core::install::scan_folder(&item.root);
        login::note_import(&format!("import: \"{}\" from {}, {} holds {} installs", item.title, item.source.name(), item.root.display(), found.len()));
        let region = self.cfg.settings.region.clone();
        let added = self.add_folder(&found, None, &region, Some(&item));
        if added.is_empty() {
            self.error = Some(format!("{} is in your library already.", item.title));
        }
        if let Some(f) = &mut self.add {
            f.imports.retain(|i| i.root != item.root);
        }
        !added.is_empty()
    }

    pub(crate) fn import_all(&mut self) -> bool {
        let n = self.add.as_ref().map_or(0, |f| f.imports.len());
        let mut any = false;
        for _ in 0..n {
            any |= self.import_one(0);
        }
        any
    }

    /// Adds the game described by the dialog; on failure the dialog stays and the error is shown.
    pub(crate) fn add_confirm(&mut self, f: AddForm) -> bool {
        let root = typed_path(&f.root);
        match Install::open(&root).and_then(|i| if i.has(&f.product) { Ok(()) } else { i.row(&f.product).map(|_| ()) }) {
            Ok(()) => {
                // No prefix given (an install moved over from Windows, say): make one of our own.
                let own = f.prefix.trim().is_empty();
                let prefix = if own { self.cfg.new_prefix(&f.product) } else { typed_path(&f.prefix) };
                self.cfg.follow_prefix(&f.product, &prefix);
                let _ = std::fs::create_dir_all(&prefix);
                login::note_import(&format!("add: {} as \"{}\", install {}, region {}, prefix {} ({})", f.product, f.name, root.display(), f.region, prefix.display(), if own { "none given: a new one, or that of another version of it" } else { "given in the dialog" }));
                let game = Game {
                    launcher_login: f.product.starts_with("wow"),
                    product: f.product,
                    root: root.canonicalize().unwrap_or(root),
                    region: f.region,
                    prefix: Some(prefix),
                    runtime: None,
                    launcher: Launcher::Proton,
                    launch_key: None,
                    exe: None,
                    args: vec![],
                    env: Default::default(),
                    install: None,
                    update_mode: None,
                    locale: None,
                    speech: None,
                    modify: None,
                    installed_tags: None,
                };
                self.cfg.games.insert(f.name.clone(), game);
                self.cfg.apply_settings();
                bnet_core::import::fill_from_client(&mut self.cfg);
                self.selected = Some(f.name.clone());
                self.save();
                self.mark_owned();
                self.check(&f.name);
                true
            }
            Err(e) => {
                login::note_import(&format!("add: {} in {} was refused: {e:#}", f.product, root.display()));
                self.error = Some(explain("The game could not be added", &format!("{e:#}")));
                false
            }
        }
    }

    // ---------- modify install ----------

    /// Opens the Modify Install window of a game and looks up what there is to choose.
    pub(crate) fn open_modify(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let mut form = ModifyForm { name: name.to_string(), unchanged: self.states.values().all(|s| s.updating.is_none()), ..Default::default() };
        let newest = match self.states.get(name).map(|s| &s.check) {
            Some(Check::Done(s)) => Some(s.remote_version.as_str()),
            _ => None,
        };
        let known = self.modify_known.get(&(game.root.clone(), game.product.clone(), game.region.clone())).filter(|c| c.is_current(&game, newest));
        if let Some(content) = known {
            form.fill(content.clone(), &game);
            self.modify = Some(form);
            return;
        }
        // It opens at once with what was found the last time.
        let file = modify_file(&game.product);
        if let Some(content) = file.as_deref().and_then(|f| Content::saved(f, &game)) {
            form.fill(Arc::new(content), &game);
            form.counting = true;
        }
        self.modify = Some(form);
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = guarded(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(Content::fetch(&game, false)));
            if let (Ok(content), Some(file)) = (&r, &file) {
                let _ = content.save(file);
            }
            send(Msg::ModifyInfo(name, r.map(Arc::new).map_err(|e| format!("{e:#}"))));
        });
    }

    /// Looks up the installed games that window knows nothing about yet, so that it opens at once the first time too.
    fn prepare_modify(&self) {
        // The tests do not ask Blizzard.
        if cfg!(test) {
            return;
        }
        let games: Vec<Game> = self.cfg.games.values().cloned().collect();
        let ahead = self.modify_ahead.clone();
        std::thread::spawn(move || {
            let _one_at_a_time = ahead.lock();
            for game in games {
                let Some(file) = modify_file(&game.product).filter(|f| Content::saved(f, &game).is_none()) else { continue };
                // The window itself says what is wrong when it is opened.
                let _ = guarded(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(Content::fetch(&game, true))?.save(&file));
            }
        });
    }

    /// A download starts or ends. Versions of a game share their files, so this is about all games.
    fn forget_modify(&mut self) {
        self.modify_known.clear();
        if let Some(f) = &mut self.modify {
            f.unchanged = false;
        }
    }

    /// Saves what the window says and downloads what is missing.
    pub(crate) fn modify_confirm(&mut self) {
        // A running download would end with the old choice.
        let Some(f) = self.modify.take_if(|f| self.states.get(&f.name).is_none_or(|s| s.updating.is_none())) else { return };
        let (Some(tags), Some(content), Some(g)) = (f.tags(&f.packages), &f.content, self.cfg.games.get_mut(&f.name)) else { return };
        f.save_languages(g);
        let changed = tags != content.tags;
        g.modify = changed.then_some(tags);
        self.save();
        if changed {
            self.start_now(&f.name, DownloadKind::Update);
        }
        self.check(&f.name);
    }

    // ---------- installing ----------

    /// The free bytes at `dir` for the install dialog, None until they are known. Looked up on a thread, one at a time: a
    /// network drive may take long to answer, or never do.
    pub(crate) fn free_space(&self, f: &AddForm, dir: &Path) -> Option<u64> {
        if f.free.0 == dir {
            return f.free.1;
        }
        if !f.free_busy.replace(true) {
            let (send, dir) = (self.sender(), dir.to_path_buf());
            std::thread::spawn(move || {
                let free = bnet_core::fresh::free_space(&dir);
                send(Msg::FreeSpace(dir, free));
            });
        }
        None
    }

    /// Asks the patch server and CDN about a product so the install dialog can offer its languages and options.
    pub(crate) fn fetch_install_info(&mut self, product: &str, region: &str) {
        let waits = self.cfg.games.iter().find(|(n, g)| g.product == product && self.asks_install(n)).map(|(n, g)| (n.clone(), g.clone()));
        let Some(f) = self.add.as_mut() else { return };
        f.product = product.to_string();
        f.region = region.to_string();
        // One that is set up already, picked here instead of on its page.
        if f.again().is_none() && waits.is_some() {
            f.set_up = waits;
        }
        // Another version of the game is there already: this one goes in its folder.
        if f.sibling_root().is_none() {
            let family = bnet_core::catalog::family_id;
            f.sibling = self.cfg.games.values().find(|g| g.product != product && family(&g.product) == family(product)).map(|g| (product.to_string(), g.root.clone()));
        }
        f.info = None;
        f.info_busy = true;
        f.info_applied.set(false);
        (f.sizes, f.sizes_busy) = (None, true);
        f.sizes_applied.set(false);
        f.picked = Arc::new(());
        // The tests do not ask Blizzard.
        if cfg!(test) {
            return;
        }
        let picked = Arc::downgrade(&f.picked);
        let sibling = f.sibling_root().map(Path::to_path_buf);
        let send = self.sender();
        let (product, region) = (product.to_string(), region.to_string());
        std::thread::spawn(move || {
            let r = guarded(|| {
                tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                    let remote = bnet_core::fresh::fetch_remote(&region, &product).await?;
                    let (info, tags) = bnet_core::fresh::installable(&remote).await?;
                    send(Msg::InstallInfo(product.clone(), Ok((info.clone(), tags))));
                    // The list of files is up to 64 MB, too much for every game passed on the way through the drop-down.
                    if picked.strong_count() == 0 {
                        return Ok(());
                    }
                    // The other versions of a game in the same folder share their files with this one.
                    let sizes = bnet_core::fresh::FileSizes::fetch(&remote, &info, sibling.as_deref(), None).await;
                    send(Msg::InstallSizes(product.clone(), sizes.ok()));
                    Ok(())
                })
            });
            if let Err(e) = r {
                send(Msg::InstallInfo(product, Err(format!("{e:#}"))));
            }
        });
    }

    /// Registers the game from the install dialog and starts downloading it.
    pub(crate) fn install_confirm(&mut self, req: InstallRequest) -> bool {
        // It may have ended while the dialog was open.
        if self.cfg.settings.unavailable.contains(&req.product) {
            self.error = Some(format!("{} is not available right now.", bnet_core::catalog::game_title(&req.product, None)));
            return false;
        }
        let Some((info, tags)) = self.add.as_ref().filter(|f| f.product == req.product).and_then(|f| Some((f.info.clone()?, &f.tags))) else {
            self.error = Some("The game's details are still being read. Try again in a moment.".into());
            return false;
        };
        if let Err(e) = bnet_core::fresh::check_choice(tags, &info.packages, &req.skip) {
            self.error = Some(explain("The install cannot start", &e.to_string()));
            return false;
        }
        let Some(entry) = bnet_core::catalog::find(&req.product) else { return false };
        if req.root.trim().is_empty() {
            self.error = Some("Choose an install folder.".into());
            return false;
        }
        let again = self.add.as_ref().and_then(|f| f.again()).map(|(n, _)| n.clone()).filter(|n| self.cfg.games.contains_key(n));
        let picked = typed_path(&req.root);
        let root = match self.add.as_ref().filter(|f| f.product == req.product) {
            Some(f) => f.install_root(picked, &info),
            None => bnet_core::fresh::install_root(&picked, &req.product, &info),
        };
        let finished = Install::open(&root).ok().and_then(|i| i.info.product(&req.product).map(|r| !r.build_key.is_empty())) == Some(true);
        // One that is set up already keeps its name and what the user set for it.
        if finished && let Some(name) = again.as_ref().filter(|n| self.cfg.games[*n].root == root) {
            // The official launcher installed it meanwhile.
            self.check(name);
            return true;
        }
        if finished {
            self.error = Some(format!("{} is already installed there. Use \"Add existing install\".", entry.name));
            return false;
        }
        if self.cfg.games.iter().any(|(n, g)| Some(n) != again.as_ref() && g.product == req.product && dl::folder_key(&g.root) == dl::folder_key(&root)) {
            self.error = Some(format!("{} is in the launcher already, in this folder", entry.name));
            return false;
        }
        let prefix = if req.prefix.trim().is_empty() { self.cfg.new_prefix(&req.product) } else { typed_path(&req.prefix) };
        // One a game has already may hold more than this install brings, also when its drive is missing right now.
        let own_prefix = dl::make_own(&prefix) && !self.uses(&prefix, "");
        self.cfg.follow_prefix(&req.product, &prefix);
        let old = again.as_ref().and_then(|n| self.cfg.games.get(n)).cloned();
        let base = bnet_core::catalog::slug(entry.name);
        let mut name = again.unwrap_or_else(|| base.clone());
        let mut n = 2;
        while old.is_none() && self.cfg.games.contains_key(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        // Whose an empty folder is shows when the download starts.
        // What a cancelled install left there can still be deleted with this one.
        let own = old.as_ref().filter(|g| g.root == root).and_then(|g| g.install.as_ref()).map(|c| c.own.clone()).unwrap_or_default();
        let choice = bnet_core::config::InstallChoice { locale: req.locale, speech: req.speech, skip: Some(req.skip), own_folder: false, own, own_prefix, cancelled: false };
        let mut game = bnet_core::fresh::new_game(&req.product, &root, &req.region, Some(prefix), &info, choice);
        if let Some(old) = old {
            game = Game { root: game.root, region: game.region, prefix: game.prefix, locale: game.locale, speech: game.speech, install: game.install, modify: None, ..old };
        }
        // The first game of its kind: without settings of its own, those of another game would be shown and saved for it.
        let settings = self.cfg.game_settings.entry(bnet_core::catalog::family_id(&req.product).to_string()).or_insert_with(|| bnet_core::config::GameSettings::of(&game));
        // The region of the game was shown, so another one was picked on purpose.
        settings.region.clone_from(&game.region);
        self.cfg.games.insert(name.clone(), game);
        // The other versions of the game share its region.
        self.cfg.apply_settings();
        self.selected = Some(name.clone());
        self.save();
        self.start_now(&name, DownloadKind::Install);
        true
    }

    // ---------- downloads ----------

    /// Starts `name` at once: whatever runs in its folder, and the newest downloads if there is no room, step back
    /// behind it in the queue.
    pub(crate) fn start_now(&mut self, name: &str, kind: DownloadKind) {
        self.keep_game(name);
        if !matches!(kind, DownloadKind::Delete { .. } | DownloadKind::Clean) && self.refused(name) {
            return;
        }
        // Settled first: a game that turns up later would take the exemption this one is about to get.
        self.scan_playing();
        self.note_playing();
        // One already running keeps its kind; it only goes first in line.
        let running = self.states.get(name).is_some_and(|s| s.updating.is_some());
        let kind = self.cfg.downloads.get(name).filter(|p| running && !p.stopped_deletion()).map_or(kind, |p| p.kind);
        dl::enqueue(&mut self.cfg.queue, &mut self.cfg.downloads, name, kind, true);
        if !self.forced.iter().any(|f| f == name) {
            self.forced.push(name.to_string());
        }
        let (displaced, queue) = self.with_world(|w| {
            let displaced = dl::displaced_by(name, w);
            let queue = dl::step_back(name, &displaced, w);
            (displaced, queue)
        });
        self.cfg.queue = queue;
        self.forced.retain(|f| !displaced.contains(f));
        for n in &displaced {
            self.stop_download(n);
        }
        self.pump();
    }

    /// Nobody can play it now, or this account cannot: it can only be deleted.
    pub(crate) fn unavailable(&self, name: &str) -> bool {
        self.cfg.games.get(name).is_some_and(|g| self.cfg.settings.unavailable.contains(&g.product))
    }

    /// Queues the update of a game that is kept up to date, unless it is paused.
    fn keep_updated(&mut self, name: &str) {
        let outdated = self.states.get(name).is_some_and(|s| s.delete.is_none() && matches!(&s.check, Check::Done(c) if !c.up_to_date));
        let held = self.cfg.downloads.get(name).is_some_and(|p| p.held);
        if outdated && self.cfg.update_mode(name) == UpdateMode::Keep && !held && !self.cfg.queue.iter().any(|q| q == name) && !self.unavailable(name) {
            self.enqueue(name, DownloadKind::Update);
        }
    }

    /// Ends the downloads of games that are not available. A paused one stays paused: an update would start by itself once
    /// the game is back, and Cancel can offer to delete the files of an install.
    fn end_unavailable(&mut self) {
        let ends = |n: &String, p: &bnet_core::config::Partial| self.unavailable(n) && !self.cleans(n) && (!p.held || p.error.is_some());
        // The update of a version without its entry in `.build.info` runs as an install, but nothing was chosen for it.
        let chosen = |n: &String, p: &bnet_core::config::Partial| self.cfg.games.get(n).is_some_and(|g| dl::begun(g, Some(p)));
        let gone: Vec<(String, bool)> = self.cfg.downloads.iter().filter(|(n, p)| ends(n, p)).map(|(n, p)| (n.clone(), chosen(n, p))).collect();
        if gone.is_empty() {
            return;
        }
        for (n, install) in gone {
            self.halt(&n);
            if !install {
                dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, &n);
            }
        }
        self.save();
        self.pump();
    }

    /// Says so when `name` is not available.
    fn refused(&mut self, name: &str) -> bool {
        let no = self.unavailable(name);
        if no {
            self.error = Some(format!("{} is not available right now.", crate::ui::game_title(self, name, &self.cfg.games[name].product)));
        }
        no
    }

    pub(crate) fn enqueue(&mut self, name: &str, kind: DownloadKind) {
        self.keep_game(name);
        if !matches!(kind, DownloadKind::Delete { .. } | DownloadKind::Clean) && self.refused(name) {
            return;
        }
        dl::enqueue(&mut self.cfg.queue, &mut self.cfg.downloads, name, kind, false);
        self.pump();
    }

    /// Takes `name` out of the queue and stops it; it keeps what it wrote and waits until started again.
    pub(crate) fn pause(&mut self, name: &str) {
        self.halt(name);
        self.save();
        self.pump();
    }

    /// Takes the game out of the launcher.
    pub(crate) fn remove_game(&mut self, name: &str) {
        // Its end is not told once the game is gone from here.
        if self.deletes(name)
            && self.states.get(name).is_some_and(|s| s.updating.is_some())
            && let Some(g) = self.cfg.games.get(name)
        {
            self.error = Some(format!("The deletion was stopped. What is not deleted yet stays in {}.", g.root.display()));
        }
        self.halt(name);
        self.cfg.games.remove(name);
        dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, name);
        self.cfg.settings.favorites.retain(|f| f != name);
        self.unused_ask.retain(|(n, _)| n != name);
        // A download still stopping keeps its state, so its folder stays shut until it has. A running game stays known as
        // running: added again it would be watched twice.
        if let Some(s) = self.states.remove(name) {
            if s.updating.is_some() {
                self.states.insert(name.into(), s);
            } else if !s.copies.is_empty() {
                self.states.insert(name.into(), GameState { copies: s.copies, ..Default::default() });
            }
        }
        if self.selected.as_deref() == Some(name) {
            self.selected = None;
            self.settings = None;
        }
        self.save();
        self.pump();
    }

    /// What the unfinished install of `name` made in its folder: cancelling may delete it.
    pub(crate) fn clearable(&self, name: &str) -> Vec<PathBuf> {
        self.cfg.games.get(name).filter(|g| dl::unfinished(&g.root, &g.product)).map(|g| self.own_entries(name, g, self.busy_beside(name, g))).unwrap_or_default()
    }

    /// Whether another version is being installed or updated in the folder of `game`, which is or was called `name`.
    fn busy_beside(&self, name: &str, game: &Game) -> bool {
        let folder = Some(dl::folder_key(&game.root));
        self.states.iter().any(|(n, s)| n != name && s.updating.is_some() && s.download_folder == folder)
    }

    /// The same as `clearable`, finished or not, without what games other than `name` or a Wine prefix need.
    fn own_entries(&self, name: &str, game: &Game, busy: bool) -> Vec<PathBuf> {
        let mut own = dl::own_entries(game, busy);
        own.retain(|p| !self.uses(p, name) && !dl::any_in(p, game.prefix.iter()));
        own
    }

    /// What stays of a deleted install for others that run in its folder goes with the last of them.
    fn hand_over(&mut self, game: &Game, deleted: &[PathBuf]) {
        let Some(c) = &game.install else { return };
        let rest: Vec<String> = c.own.iter().filter(|n| !deleted.contains(&game.root.join(n))).cloned().collect();
        let root = dl::folder_key(&game.root);
        for c in self.cfg.games.values_mut().filter(|g| dl::folder_key(&g.root) == root).filter_map(|g| g.install.as_mut()) {
            c.own.extend(rest.iter().cloned());
        }
        self.save();
    }

    /// The Wine prefix of `name`, when the launcher made it, no other game uses it, and the game is not in it: files kept
    /// from it would go too.
    pub(crate) fn own_prefix(&self, name: &str) -> Option<PathBuf> {
        let ours = dl::folder_key(&PathBuf::from(std::env::var_os("HOME")?).join(".local/share/bnet-client"));
        let made = |p: &Path| p.starts_with(&ours) && *p != ours && *p != ours.join("prefixes");
        let game = self.cfg.games.get(name)?;
        game.prefix.clone().filter(|p| made(&dl::folder_key(p)) && !self.shared_prefix(p, name, &game.product) && !dl::any_in(p, [&game.root].into_iter()))
    }

    /// Why `name` cannot be deleted now.
    fn delete_blocked(&self, name: &str) -> Option<&'static str> {
        let game = self.cfg.games.get(name)?;
        if self.states.get(name).is_some_and(|s| s.updating.is_some() && !s.cancelling) {
            return Some("the game is being downloaded, pause that first");
        }
        let root = &game.root;
        // Only a version's own folder goes when there are others.
        let (goes, last) = bnet_core::cleanup::deletion(game).map_or_else(|_| (root.clone(), false), |d| (d.dir, d.last));
        if last && self.cfg.unfinished_beside(name, root).next().is_some() {
            return Some("another version in this folder has an unfinished download, finish or cancel that first");
        }
        let inside = |g: &Game| g.prefix.as_ref().is_some_and(|p| dl::any_in(&goes, [p].into_iter())) || (dl::folder_key(&g.root) != dl::folder_key(root) && dl::any_in(&goes, [&g.root].into_iter()));
        // Once that is gone this one may be the last, and then more goes than the question said.
        let going = |n: &String| self.deletes(n) || self.states.get(n).is_some_and(|s| s.delete.is_some());
        if self.cfg.games.iter().any(|(n, g)| n != name && dl::folder_key(&g.root) == dl::folder_key(root) && going(n)) {
            return Some("another version in this folder is being deleted, wait until that is done");
        }
        self.cfg.games.values().any(inside).then_some("another game or a Wine prefix is inside its folder")
    }

    /// The products in the folder of `name` whose install was cancelled or did not get far. No installed version needs that
    /// data. The folder tells most of them: one may come from elsewhere, or be removed from the launcher.
    pub(crate) fn kept_beside(&self, name: &str) -> Vec<String> {
        let folder = self.download_folder(name);
        // The folder of a game without marks does not tell of one beside a finished one.
        let finished = |g: &Game| Install::open(&g.root).is_ok_and(|i| i.info.product(&g.product).is_some_and(|r| !r.build_key.is_empty()));
        let kept = |g: &Game| g.install.as_ref().is_some_and(|c| c.cancelled) && !finished(g);
        let cancelled = self.cfg.games.iter().filter(|(n, g)| *n != name && self.download_folder(n) == folder && kept(g)).map(|(_, g)| g.product.clone());
        let mut out = self.cfg.games.get(name).map(|g| bnet_core::cleanup::leftovers(&g.root)).unwrap_or_default();
        out.extend(cancelled);
        out.sort();
        out.dedup();
        out
    }

    /// Asks whether to delete an installed game.
    pub(crate) fn ask_delete(&mut self, name: &str) {
        if self.scan_playing() {
            self.pump();
        }
        let Some(game) = self.cfg.games.get(name) else { return };
        let what = match self.delete_blocked(name) {
            Some(why) => Err(anyhow::anyhow!(why)),
            None => bnet_core::cleanup::deletion(game),
        };
        match what {
            Ok(mut what) => {
                // Nothing lists yet what a download that is not finished needs of the shared data.
                for label in self.cfg.unfinished_beside(name, &game.root).map(|g| bnet_core::catalog::product_label(&g.product)) {
                    if !what.waiting.contains(&label) {
                        what.waiting.push(label);
                    }
                }
                let prefix = self.own_prefix(name).filter(|p| !bnet_core::cleanup::holds_program(p));
                self.delete_ask = Some((name.to_string(), what, prefix));
            }
            Err(e) => self.error = Some(format!("The game cannot be deleted: {e:#}")),
        }
    }

    /// The answer to `ask_delete`.
    pub(crate) fn delete_game(&mut self, keep: bool, prefix: bool) {
        if let Some((name, what, own_prefix)) = self.delete_ask.take() {
            // A download may have started while the question was open.
            if let Some(why) = self.delete_blocked(&name) {
                self.error = Some(format!("The game cannot be deleted: {why}"));
                return;
            }
            if let Some(g) = self.cfg.games.get_mut(&name) {
                // Installed again, it gets the same languages. Its folder may still have the player's own files then.
                let mut choice = g.install.take();
                if Install::open(&g.root).is_ok_and(|i| i.row(&g.product).is_ok()) {
                    let (locale, speech) = login::locales_of(g);
                    if let Some(c) = &mut choice {
                        (c.locale, c.speech) = (locale, Some(speech));
                    } else {
                        // Which optional parts it had is not known, so none is saved as chosen.
                        g.locale.get_or_insert(locale);
                        g.speech.get_or_insert(speech);
                    }
                }
                g.install = choice.map(|c| bnet_core::config::InstallChoice { own_folder: false, own: vec![], own_prefix: false, ..c });
            }
            let kind = DownloadKind::Delete { keep, prefix: prefix && own_prefix.is_some(), last: what.last };
            self.states.entry(name.clone()).or_default().asked = what.named(keep);
            let asked = self.cfg.games.get(&name).and_then(|g| g.prefix.clone());
            match self.states.get_mut(&name).filter(|s| s.updating.is_some()) {
                Some(stopping) => stopping.delete = Some((kind, asked)),
                None => self.start_now(&name, kind),
            }
        }
    }

    /// The Wine prefix the launcher made for the install of `name`, when no other game uses it and no game lies in it.
    pub(crate) fn clearable_prefix(&self, name: &str) -> Option<PathBuf> {
        let game = self.cfg.games.get(name).filter(|g| g.install.as_ref().is_some_and(|c| c.own_prefix))?;
        game.prefix.clone().filter(|p| !self.shared_prefix(p, name, &game.product) && !dl::any_in(p, std::iter::once(&game.root)))
    }

    /// Whether the Wine prefix `p` of `name`, a version of `product`, is not only its own: another game uses it, one that
    /// was removed from the launcher may have its saves in it, or new games get it.
    fn shared_prefix(&self, p: &Path, name: &str, product: &str) -> bool {
        let family = bnet_core::catalog::family_id(product);
        let removed = self.cfg.game_settings.iter().filter(|(f, _)| *f != family).filter_map(|(_, s)| s.prefix.as_ref());
        self.uses(p, name) || dl::any_in(p, removed.chain(&self.cfg.settings.prefix))
    }

    /// Whether a game other than `name` has its folder or its Wine prefix in `dir`.
    fn uses(&self, dir: &Path, name: &str) -> bool {
        let others = self.cfg.games.iter().filter(|(n, _)| *n != name).map(|(_, g)| g);
        dl::any_in(dir, others.flat_map(|g| std::iter::once(&g.root).chain(&g.prefix)))
    }

    /// Asks what to do with the files of an unfinished install; false when there is nothing to ask. `remove` is whether
    /// the game leaves the launcher even if they are kept.
    pub(crate) fn ask_cancel(&mut self, name: &str, remove: bool) -> bool {
        let own = self.clearable(name);
        self.cancel_ask = (!own.is_empty()).then(|| {
            let prefix = self.clearable_prefix(name).filter(|p| !bnet_core::cleanup::holds_program(p));
            (name.to_string(), remove, own, prefix)
        });
        self.cancel_ask.is_some()
    }

    /// Stops the download of `name` for good. Files only its install put there are asked about first. An update just
    /// pauses: one that is kept up to date would start again.
    pub(crate) fn cancel(&mut self, name: &str) {
        if self.ask_cancel(name, false) {
            return;
        }
        self.end_download(name);
    }

    /// Stops the download of `name`: an install for good, while an update pauses.
    fn end_download(&mut self, name: &str) {
        let install = self.installs(name);
        let own = self.clearable(name);
        self.halt(name);
        if install {
            dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, name);
            if let Some(c) = self.cfg.games.get_mut(name).and_then(|g| g.install.as_mut()) {
                if c.own_folder {
                    c.own = dl::names(&own);
                }
                // The Wine prefix may be used for anything from now on.
                (c.cancelled, c.own_folder, c.own_prefix) = (true, false, false);
            }
        }
        self.save();
        self.pump();
    }

    /// An install of `name` runs, waits or is paused. The update of a version `.build.info` leaves out runs as one too,
    /// but has no saved choice. Installs of earlier versions of this launcher may have none either.
    pub(crate) fn installs(&self, name: &str) -> bool {
        self.cfg.downloads.get(name).is_some_and(|p| p.kind == DownloadKind::Install)
            && (self.missing(name) || self.cfg.games.get(name).is_some_and(|g| g.install.is_some()))
    }

    /// Nothing of `name` is in its folder that could be played or updated.
    fn missing(&self, name: &str) -> bool {
        matches!(self.states.get(name).map(|s| &s.check), Some(Check::NotInstalled)) && !self.outdated(name)
    }

    /// Whether something goes on for a game that is not installed: not what is left of an update or a repair.
    pub(crate) fn install_record(&self, name: &str) -> bool {
        self.cfg.downloads.get(name).is_some_and(|p| !matches!(p.kind, DownloadKind::Update | DownloadKind::Repair))
    }

    /// Nothing of `name` is installed or on its way, so what to install is asked before it starts.
    pub(crate) fn asks_install(&self, name: &str) -> bool {
        self.missing(name) && !self.install_record(name) && !self.unavailable(name) && self.cfg.games.get(name).is_some_and(|g| bnet_core::catalog::find(&g.product).is_some())
    }

    /// The answer to `ask_cancel`; the Wine prefix goes only along with the files.
    pub(crate) fn cancel_install(&mut self, delete: bool, delete_prefix: bool) {
        let Some((name, remove, listed, asked)) = self.cancel_ask.take() else { return };
        if !delete {
            return if remove { self.remove_game(&name) } else { self.end_download(&name) };
        }
        // Looked at again: the install may have finished while the question was open.
        let own = self.clearable(&name);
        let Some(mut game) = self.cfg.games.get(&name).filter(|_| !own.is_empty()).cloned() else {
            self.error = Some("Nothing was deleted: the install has finished, or its files are gone.".into());
            return;
        };
        // Or it went on, and the list was too short.
        if own != listed {
            self.ask_cancel(&name, remove);
            return;
        }
        // Not what somebody puts there until the download has stopped.
        if let Some(c) = game.install.as_mut().filter(|c| c.own_folder) {
            (c.own_folder, c.own) = (false, dl::names(&own));
        }
        let prefix = self.clearable_prefix(&name).filter(|p| delete_prefix && asked.as_ref() == Some(p));
        let st = self.states.entry(name.clone()).or_default();
        // With no download to wait for, one that has just ended stands in, which keeps the folder shut as well.
        if st.updating.is_none() {
            st.updating = Some(Arc::default());
            st.download_folder = Some(dl::folder_key(&game.root));
            self.sender()(Msg::UpdateDone(name.clone(), Err("cancelled".into())));
        }
        self.states.entry(name.clone()).or_default().clear = Some((game, prefix));
        self.remove_game(&name);
    }

    /// The download of `name` is not one: it deletes what the game no longer needs, or the game.
    pub(crate) fn cleans(&self, name: &str) -> bool {
        self.deletes(name) || self.cfg.downloads.get(name).is_some_and(|p| p.kind == DownloadKind::Clean)
    }

    /// The game is being deleted, or queued for it.
    pub(crate) fn deletes(&self, name: &str) -> bool {
        self.cfg.downloads.get(name).is_some_and(|p| matches!(p.kind, DownloadKind::Delete { .. }))
    }

    /// No download of any version in the folder of `name` is unfinished, its own included.
    fn may_clean(&self, name: &str) -> bool {
        self.cfg.games.get(name).is_some_and(|g| !self.cfg.downloads.contains_key(name) && self.cfg.unfinished_beside(name, &g.root).next().is_none())
    }

    /// An installed version in the folder of `name`, itself if it can: cleaning up works on the data they share.
    fn installed_beside(&self, name: &str) -> Option<String> {
        let folder = self.download_folder(name)?;
        let fits = |n: &&str| matches!(self.states.get(*n).map(|s| &s.check), Some(Check::Done(_))) && self.download_folder(n).as_ref() == Some(&folder);
        std::iter::once(name).chain(self.cfg.games.keys().map(String::as_str)).find(fits).map(Into::into)
    }

    /// Whether the menu of `name` offers to clean up; it does so for a version that is not installed too.
    pub(crate) fn can_clean(&self, name: &str) -> bool {
        self.installed_beside(name).is_some() && !self.folder_downloading(name) && !self.folder_plays(name)
    }

    /// The version whose data is being deleted in the folder of `name`, which can be another one.
    pub(crate) fn cleaning_in_folder(&self, name: &str) -> Option<&str> {
        let folder = self.download_folder(name)?;
        self.states.iter().find(|(n, s)| s.updating.is_some() && self.cleans(n) && self.download_folder(n).as_ref() == Some(&folder)).map(|(n, _)| n.as_str())
    }

    /// Looks for data to delete in the folder of `name`, because the user asked.
    pub(crate) fn ask_clean(&mut self, name: &str) {
        let Some(name) = self.installed_beside(name) else { return };
        if !self.may_clean(&name) {
            self.error = Some(CLEAN_BLOCKED.into());
            return;
        }
        self.unused_ask.insert(0, (name.clone(), None));
        self.look_for_unused(&name, true);
    }

    /// Counts the data no installed version needs, to ask about it.
    fn look_for_unused(&self, name: &str, asked: bool) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let given_up = self.kept_beside(name);
        let (send, name) = (self.sender(), name.to_string());
        std::thread::spawn(move || {
            let found = guarded(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(bnet_core::cleanup::unused(&game, &given_up)));
            send(Msg::Unused(name, found.map(|bytes| (bytes, given_up)).map_err(|e| format!("{e:#}")), asked));
        });
    }

    /// The answer to the first of `unused_ask`.
    pub(crate) fn unused_answer(&mut self, delete: bool) {
        if self.unused_ask.is_empty() {
            return;
        }
        let (name, found) = self.unused_ask.remove(0);
        // Looked at again: a download may have begun while the question was open.
        if delete && self.may_clean(&name) {
            self.states.entry(name.clone()).or_default().asked = found.map(|(_, given_up)| given_up).unwrap_or_default();
            self.enqueue(&name, DownloadKind::Clean);
        } else if delete {
            self.error = Some(CLEAN_BLOCKED.into());
        }
    }

    pub(crate) fn pause_all(&mut self) {
        for n in self.cfg.queue.clone() {
            self.halt(&n);
        }
        self.save();
        self.pump();
    }

    pub(crate) fn start_all(&mut self) {
        for n in self.available() {
            let kind = self.resume_kind(&n);
            dl::enqueue(&mut self.cfg.queue, &mut self.cfg.downloads, &n, kind, false);
        }
        self.pump();
    }

    pub(crate) fn move_in_queue(&mut self, name: &str, to: usize) {
        // One told to stop is listed as queued already.
        let running: Vec<String> = self.states.iter().filter(|(_, s)| s.updating.is_some() && !s.cancelling).map(|(n, _)| n.clone()).collect();
        dl::move_waiting(&mut self.cfg.queue, &running, name, to);
        self.pump();
    }

    /// What starting `name` again downloads: an install until it is installed, else what it was paused as, else an update.
    pub(crate) fn resume_kind(&self, name: &str) -> DownloadKind {
        let saved = self.cfg.downloads.get(name).filter(|p| !p.stopped_deletion()).map(|p| p.kind);
        if !matches!(saved, Some(DownloadKind::Delete { .. })) && matches!(self.states.get(name).map(|s| &s.check), Some(Check::NotInstalled)) {
            return DownloadKind::Install;
        }
        saved.unwrap_or(DownloadKind::Update)
    }

    fn scan_due(&self) -> bool {
        self.playing_scanned.is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
    }

    /// Looks which games run, whoever started them; true if that changed. It reads all of /proc, so not on every pump.
    fn scan_playing(&mut self) -> bool {
        // Versions sharing a folder count once.
        let roots: BTreeSet<&Path> = self.cfg.games.values().map(|g| g.root.as_path()).collect();
        let found: Vec<PathBuf> = bnet_core::update::running_in(roots.into_iter()).into_iter().map(dl::folder_key).collect();
        self.playing_scanned = Some(Instant::now());
        let changed = found != self.playing_found;
        self.playing_found = found;
        changed
    }

    /// Some game runs, as far as the queue knows.
    fn game_runs(&self) -> bool {
        !self.playing_found.is_empty() || self.states.values().any(|s| !s.copies.is_empty())
    }

    /// Start now outlasts "pause while playing" only when pressed during a game, so the first game to start ends it.
    fn note_playing(&mut self) {
        let playing = self.game_runs();
        if playing && !self.was_playing {
            self.forced.clear();
        }
        self.was_playing = playing;
    }

    /// Starts what the queue's rules allow and stops what they hold back, then saves a changed queue. Everything that
    /// changes the queue, the settings or which games run ends here.
    pub(crate) fn pump(&mut self) {
        if !self.live {
            return;
        }
        if !self.cfg.queue.is_empty() && self.scan_due() {
            self.scan_playing();
        }
        self.note_playing();
        self.limiter.set_rate(self.cfg.settings.effective_limit(self.was_playing));
        let plan = self.with_world(dl::schedule);
        for n in &plan.stop {
            self.stop_download(n);
        }
        for n in &plan.start {
            self.spawn_download(n);
        }
        if self.cfg.queue != self.queue_saved || !plan.start.is_empty() {
            self.save();
        }
    }

    /// Some download runs in `name`'s folder (its own included).
    pub(crate) fn folder_downloading(&self, name: &str) -> bool {
        let Some(folder) = self.download_folder(name) else { return false };
        self.states.iter().any(|(n, s)| s.updating.is_some() && self.download_folder(n).as_ref() == Some(&folder))
    }

    /// Its files are there, but without an entry in `.build.info`, so it has to be updated before it can be played.
    pub(crate) fn outdated(&self, name: &str) -> bool {
        self.states.get(name).is_some_and(|s| s.unlisted && matches!(s.check, Check::NotInstalled))
    }

    /// The version an outdated one has, and the newest of its region: another one may have been set since they were found.
    pub(crate) fn builds(&self, name: &str) -> Option<(&str, &str)> {
        let (region, old, new) = self.states.get(name)?.builds.as_ref()?;
        (self.cfg.games.get(name)?.region == *region).then_some((old, new))
    }

    /// The version of an `outdated` one whose program is the newest already: the official client leaves out such ones too.
    /// An unfinished update may have written its program before the rest.
    pub(crate) fn newest(&self, name: &str) -> Option<&str> {
        let unfinished = self.cfg.downloads.contains_key(name);
        let (old, new) = self.builds(name).filter(|_| self.outdated(name) && !unfinished)?;
        (old == new).then_some(new)
    }

    pub(crate) fn has_update(&self, name: &str) -> bool {
        self.outdated(name) && self.newest(name).is_none() || matches!(self.states.get(name).map(|s| &s.check), Some(Check::Done(s)) if !s.up_to_date)
    }

    /// The set-up games that could be downloaded and are not queued: the paused ones, last started first, then the
    /// updates by the name shown.
    pub(crate) fn available(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .cfg
            .games
            .keys()
            .filter(|n| !self.cfg.queue.contains(n) && !self.deletes(n) && (!self.unavailable(n) || self.cleans(n)) && !self.asks_install(n))
            .filter(|n| {
                let check = self.states.get(*n).map(|s| &s.check);
                self.cfg.downloads.get(*n).is_some_and(|p| p.held)
                    || (matches!(check, Some(Check::NotInstalled)) && (self.outdated(n) || self.cfg.downloads.contains_key(*n)))
                    || matches!(check, Some(Check::Done(s)) if !s.up_to_date)
            })
            .cloned()
            .collect();
        out.sort_by_cached_key(|n| {
            let p = self.cfg.downloads.get(n);
            let paused = p.is_some_and(|p| p.held) || (matches!(self.states.get(n).map(|s| &s.check), Some(Check::NotInstalled)) && !self.outdated(n));
            (dl::rank(paused, p), crate::ui::game_title(self, n, &self.cfg.games[n].product))
        });
        out
    }

    /// What a click on the game's main button does: pauses its download, starts one, or plays.
    pub(crate) fn main_action(&mut self, name: &str) {
        let switched = self.just_switched(name);
        let st = self.states.entry(name.into()).or_default();
        if st.cancelling || switched {
            return;
        }
        if st.updating.is_some() {
            // Stopping a deletion ends it for good.
            if !self.cleans(name) {
                self.pause(name);
            }
            return;
        }
        match self.download_kind(name) {
            Some(kind) => self.start_now(name, kind),
            None => self.play(name),
        }
    }

    /// What the page's main button downloads: the queued kind, an install or an update; `None` is Play.
    pub(crate) fn download_kind(&self, name: &str) -> Option<DownloadKind> {
        if self.cfg.queue.iter().any(|q| q == name) {
            return self.cfg.downloads.get(name).map(|p| p.kind);
        }
        match self.states.get(name).map(|s| &s.check) {
            Some(Check::NotInstalled) => Some(DownloadKind::Install),
            Some(Check::Done(s)) if !s.up_to_date => Some(DownloadKind::Update),
            _ => None,
        }
    }

    fn download_folder(&self, name: &str) -> Option<PathBuf> {
        self.cfg.games.get(name).map(|g| dl::folder_key(&g.root)).or_else(|| self.states.get(name).and_then(|s| s.download_folder.clone()))
    }

    /// Folders a game runs in, whoever started it.
    fn playing_folders(&self) -> Vec<PathBuf> {
        let started = self.states.iter().filter(|(_, s)| !s.copies.is_empty()).filter_map(|(n, _)| self.download_folder(n));
        started.chain(self.playing_found.iter().cloned()).collect()
    }

    /// `name` is queued and a running game is what holds it back.
    pub(crate) fn waits_for_game(&self, name: &str) -> bool {
        let held = self.cfg.settings.pause_while_playing && self.game_runs() && !self.forced.iter().any(|f| f == name);
        held || self.folder_plays(name)
    }

    /// A game runs in the folder of `name`, which may be another version of it.
    pub(crate) fn folder_plays(&self, name: &str) -> bool {
        self.download_folder(name).is_some_and(|f| self.playing_folders().contains(&f))
    }

    fn with_world<R>(&self, f: impl FnOnce(&World) -> R) -> R {
        let mut running: Vec<(&String, Option<Instant>)> = self.states.iter().filter(|(_, s)| s.updating.is_some()).map(|(n, s)| (n, s.started)).collect();
        running.sort_by_key(|r| r.1);
        let running: Vec<String> = running.into_iter().map(|r| r.0.clone()).collect();
        let stopping: Vec<String> = running.iter().filter(|n| self.states[*n].cancelling).cloned().collect();
        let folder = |n: &str| self.download_folder(n);
        let playing = self.playing_folders();
        let hold_all = self.cfg.settings.pause_while_playing && self.game_runs();
        f(&World {
            queue: &self.cfg.queue,
            running: &running,
            stopping: &stopping,
            folder: &folder,
            playing: &playing,
            hold_all,
            forced: &self.forced,
            cap: self.cfg.settings.downloads_at_once as usize,
        })
    }

    fn halt(&mut self, name: &str) {
        // Of a game being deleted, the end of its thread tells whether it is gone.
        let deleting = self.deletes(name) && self.states.get(name).is_some_and(|s| s.updating.is_some());
        if self.cleans(name) && !deleting {
            // Stopped for good: what is left to delete is asked about after the next update.
            dl::finished(&mut self.cfg.queue, &mut self.cfg.downloads, name);
        } else {
            dl::hold(&mut self.cfg.queue, &mut self.cfg.downloads, name, None);
        }
        self.stop_download(name);
        self.forced.retain(|f| f != name);
        self.keep_game(name);
    }

    /// Calls off a deletion that waits for the download to stop: the game was started again, paused or removed since.
    fn keep_game(&mut self, name: &str) {
        if let Some(s) = self.states.get_mut(name) {
            s.delete = None;
        }
    }

    /// Tells a running download to stop; it counts as running until its thread says it ended.
    fn stop_download(&mut self, name: &str) {
        if let Some(st) = self.states.get_mut(name)
            && let Some(c) = &st.updating
        {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
            st.cancelling = true;
        }
    }

    /// What a download of `game`, called `name`, installs. For an install without a saved choice it is saved: cancelling
    /// goes by what is noted there.
    pub(crate) fn choice_for(&mut self, name: &str, game: &Game, kind: DownloadKind) -> bnet_core::config::InstallChoice {
        if let Some(c) = &game.install {
            return c.clone();
        }
        let inst = Install::open(&game.root).ok();
        let tags = inst.as_ref().map_or_else(|| game.installed_tags.clone(), |i| i.language_tags(game)).unwrap_or_default();
        let (locale, speech) = dl::locales(game, &tags);
        // A language picked for the game goes before what is installed.
        let (locale, speech) = (game.locale.clone().unwrap_or(locale), game.speech.clone().unwrap_or(speech));
        let choice = bnet_core::config::InstallChoice { locale, speech: Some(speech), skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled: false };
        // Not by what the last check said: after a start of the launcher it may still run. A version `.build.info` only
        // leaves out is updated.
        let update = kind != DownloadKind::Install || inst.is_some_and(|i| i.unlisted().contains(&game.product));
        if !update && let Some(g) = self.cfg.games.get_mut(name) {
            g.install = Some(choice.clone());
            self.save();
        }
        choice
    }

    /// Runs the queued download of `name` on a thread; an interrupted one resumes from what was committed.
    fn spawn_download(&mut self, name: &str) {
        let Some(p) = self.cfg.downloads.get_mut(name) else { return };
        p.started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let kind = p.kind;
        if kind == DownloadKind::Install
            && let Some(g) = self.cfg.games.get_mut(name)
            && dl::disown(g)
        {
            self.save();
        }
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        // Looked at again: it may have changed since the question was answered.
        let shared = self.cfg.unfinished_beside(name, &game.root).next().is_none();
        let blocked = match kind {
            DownloadKind::Delete { .. } => self.delete_blocked(name),
            DownloadKind::Clean if !shared => Some("another version in this folder has an unfinished download"),
            _ => None,
        };
        self.forget_modify();
        let choice = self.choice_for(name, &game, kind);
        let limiter = self.limiter.clone();
        let send = Arc::new(self.sender());
        let st = self.states.entry(name.into()).or_default();
        let asked = st.asked.clone();
        if let Check::Done(s) = &st.check {
            dl::new_build(&mut self.cfg.downloads, name, &s.remote_version);
        }
        if kind == DownloadKind::Install {
            st.check = Check::NotInstalled;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        st.updating = Some(cancel.clone());
        st.started = Some(Instant::now());
        st.switched = st.started;
        st.cancelling = false;
        st.download_folder = Some(dl::folder_key(&game.root));
        st.progress = None;
        st.samples.clear();
        let name = name.to_string();
        let deletes = matches!(kind, DownloadKind::Delete { .. } | DownloadKind::Clean);
        std::thread::spawn(move || {
            if deletes {
                login::note_launcher(&format!("{name}: {kind:?} of {} in {} starts", game.product, game.root.display()));
            }
            let r = guarded(|| {
                let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
                // An install and a repair look at every file; an update only at what changed.
                let opts = Options { dry_run: false, force: kind != DownloadKind::Update, concurrency: 16, cancel, limiter };
                let (s, n) = (send.clone(), name.clone());
                let rep = move |e: Event| match e {
                    Event::Log(line) if deletes => login::note_launcher(&format!("{n}: {line}")),
                    Event::Log(_) => {}
                    Event::New(names) => s(Msg::New(n.clone(), names)),
                    Event::Progress { done, total, bytes_done, bytes_total, flow } => s(Msg::Progress(n.clone(), done, total, bytes_done, bytes_total, flow)),
                };
                if let Some(why) = blocked {
                    anyhow::bail!(why);
                }
                if let DownloadKind::Delete { keep, last, .. } = kind {
                    rt.block_on(bnet_core::cleanup::delete_version(&game, keep, last, &asked, shared, &opts.cancel, &rep))
                } else if kind == DownloadKind::Clean {
                    rt.block_on(bnet_core::cleanup::delete_unused(&game, &asked, &opts.cancel, &rep))
                } else if kind == DownloadKind::Install {
                    rt.block_on(bnet_core::fresh::install(&game, &choice, &opts, &rep))
                } else {
                    let inst = Install::open(&game.root)?;
                    rt.block_on(update::update(&inst, &game, &opts, &rep))
                }
            });
            let r = r.map_err(|e| format!("{e:#}"));
            if deletes {
                login::note_launcher(&format!("{name}: {}", r.as_ref().err().map_or("done", |e| e)));
            }
            send(Msg::UpdateDone(name, r));
        });
    }

    // ---------- chat ----------

    /// What chat signs in with: the language of the selected game, else of any, and the region of the account.
    fn chat_game(&self) -> Game {
        let region = self.cfg.settings.region.clone();
        match self.selected.as_ref().and_then(|n| self.cfg.games.get(n)).or_else(|| self.cfg.games.values().next()) {
            Some(g) => Game { region, ..g.clone() },
            None => account_game(region),
        }
    }

    pub(crate) fn chat_logged_in(&self) -> bool {
        login::chat_login_saved(&self.cfg.settings.region)
    }

    pub(crate) fn drop_social(&mut self) {
        self.social = None;
        self.social_run += 1;
        self.ticket_wants.clear();
        self.gifts_busy = false;
        self.chat = Chats::default();
        self.chat.dirty = true;
        self.forget_owned();
    }

    /// The next login may be another account's: until its games are known, all are shown.
    fn forget_owned(&mut self) {
        self.possessions = None;
        let (offers, s) = (&self.offers, &mut self.cfg.settings);
        let before = (std::mem::take(&mut s.not_owned), s.unavailable.clone());
        // What Blizzard has ended stays so for every account, and offline nobody knows which those are.
        s.unavailable.retain(|p| offers.get(bnet_core::catalog::family_id(p)).is_none_or(|o| crate::official::unavailable(p, o, None, &s.region) == Some(true)));
        if !before.0.is_empty() || before.1 != s.unavailable {
            self.save();
        }
    }

    /// Whether the chat connection can make this game's login. It works in the game's region too, so no second sign-in
    /// is needed there.
    fn chat_makes_login(&self, game: &Game) -> bool {
        matches!(self.chat.link, crate::chat::Link::Online) && self.social.is_some() && login::same_accounts(&game.region, &self.cfg.settings.region)
    }

    /// Notes which games the account does not have, for the library, and which versions cannot be played. What is not
    /// known stays as it was.
    fn mark_owned(&mut self) {
        use bnet_core::catalog::{family_id, family_products};
        let (games, s) = (&self.cfg.games, &mut self.cfg.settings);
        let before = (s.not_owned.clone(), s.unavailable.clone());
        let mark = |set: &mut BTreeSet<String>, product: &str, yes| if yes { set.insert(product.to_string()) } else { set.remove(product) };
        for (family, offer) in &self.offers {
            if let Some(have) = &self.possessions {
                mark(&mut s.not_owned, family, !crate::official::owned(family, offer, have, &s.region));
            }
            let products: BTreeSet<&str> = family_products(family).into_iter().chain(games.values().map(|g| g.product.as_str()).filter(|p| family_id(p) == family || offer.lists(p))).collect();
            for p in products {
                // One played with an account of another region: what this account has says nothing about it.
                let other = games.values().any(|g| g.product == p && !login::same_accounts(&g.region, &s.region));
                let have = self.possessions.as_ref().filter(|_| !other);
                if let Some(yes) = crate::official::unavailable(p, offer, have, &s.region).or(other.then_some(false)) {
                    mark(&mut s.unavailable, p, yes);
                }
            }
        }
        let changed = before.1 != s.unavailable;
        if changed {
            login::note_launcher(&format!("not available: {}", s.unavailable.iter().cloned().collect::<Vec<_>>().join(" ")));
        }
        if changed || before.0 != s.not_owned {
            self.save();
        }
        self.end_unavailable();
        // One that is available again, to this account or at all, missed its update meanwhile.
        for n in self.cfg.games.keys().cloned().collect::<Vec<_>>() {
            self.keep_updated(&n);
        }
    }

    /// The account's region was changed in the settings: chat and the shop move there.
    pub(crate) fn region_changed(&mut self) {
        self.drop_social();
        self.forget_web();
        self.web_started = false;
        // The pages, gifts and news remembered so far are the old region's.
        (self.shop_url, self.news_url, self.gifts, self.news_slug) = (None, None, None, None);
        self.start_social();
    }

    /// Connects to chat when a chat login is saved; credentials are prepared off the UI thread.
    pub(crate) fn start_social(&mut self) {
        if self.social.is_some() || self.social_busy {
            return;
        }
        let game = self.chat_game();
        if !self.chat_logged_in() {
            return;
        }
        self.social_busy = true;
        self.chat.link = crate::chat::Link::Connecting;
        self.chat.dirty = true;
        let send = self.sender();
        let run = self.social_run;
        std::thread::spawn(move || send(Msg::SocialCreds(run, login::chat_credentials(&game).map_err(|e| format!("{e:#}")))));
    }

    /// Every version of a game family the version list shows: its title, the game it is set up as (if it is), its product.
    pub(crate) fn version_entries(&self, family: &str) -> Vec<(String, Option<String>, String)> {
        use bnet_core::catalog::{family_id, game_title as title_of};
        let ordered = self.ordered_games();
        let mut out: Vec<(String, Option<String>, String)> = Vec::new();
        for p in bnet_core::catalog::family_products(family) {
            match ordered.iter().find(|n| self.cfg.games[*n].product == p) {
                Some(n) => out.push((crate::ui::game_title(self, n, p), Some(n.clone()), p.to_string())),
                None if self.cfg.settings.unavailable.contains(p) => {}
                None => out.push((title_of(p, None), None, p.to_string())),
            }
        }
        // Versions set up here that the list above does not know (test realms and the like).
        for n in &ordered {
            let g = &self.cfg.games[n];
            if family_id(&g.product) == family && !out.iter().any(|(_, _, p)| *p == g.product) {
                out.push((crate::ui::game_title(self, n, &g.product), Some(n.clone()), g.product.clone()));
            }
        }
        out
    }

    /// The versions shown side by side, in order, with the page's own among them; just that one when none are chosen.
    /// The list is kept as the user arranged it, so the page's version stays where it is when another one takes its place.
    pub(crate) fn shown_versions(&self, page: &str) -> Vec<String> {
        let entries = self.version_entries(bnet_core::catalog::family_id(page));
        arrange(&self.cfg.settings.side_by_side, |p| entries.iter().any(|(_, _, q)| q == p), page)
    }

    /// The page moved from one version to another: the new one takes the old one's place among those shown, unless it is shown already.
    pub(crate) fn follow_version(&mut self, from: Option<String>, to: Option<String>) {
        use bnet_core::catalog::family_id;
        let (Some(from), Some(to)) = (from, to) else { return };
        if from == to || family_id(&from) != family_id(&to) {
            return;
        }
        if take_place(&mut self.cfg.settings.side_by_side, &from, &to) {
            self.save();
        }
    }

    /// The product whose page is shown: a version waiting to be installed, else the selected game's.
    pub(crate) fn page_product(&self) -> Option<String> {
        let name = self.selected.as_ref().filter(|n| self.cfg.games.contains_key(*n))?;
        let game = &self.cfg.games[name];
        match &self.virtual_version {
            Some((n, p)) if n == name && !self.version_entries(bnet_core::catalog::family_id(&game.product)).iter().any(|(_, g, q)| q == p && g.is_some()) => Some(p.clone()),
            _ => Some(game.product.clone()),
        }
    }

    /// Asks the service about the accounts of the selected game's login, when the chat connection is up.
    pub(crate) fn request_account_status(&mut self) {
        if self.social.is_none() || !matches!(self.chat.link, crate::chat::Link::Online) {
            return;
        }
        let Some(name) = self.selected.clone() else { return };
        let Some(saved) = self.account(&name) else { return };
        let Ok((_, region)) = bnet_core::bgs::endpoint(&saved.region) else { return };
        let program = bnet_core::bgs::program_code(if saved.key.is_empty() { "WoW" } else { &saved.key });
        // The page's version and the ones beside it. A development build has no license here: it asks in the game.
        let products: Vec<String> = self.page_product().into_iter().chain(self.cfg.settings.side_by_side.iter().cloned()).collect();
        for product in products {
            for l in saved.licenses_for(&product) {
                if self.account_asked.get(&l.id).is_some_and(|t| t.elapsed() < Duration::from_secs(600)) {
                    continue;
                }
                self.account_asked.insert(l.id, Instant::now());
                self.chat_send(social::Command::AccountStatus { id: l.id, program, region });
            }
        }
    }

    pub(crate) fn chat_send(&self, c: social::Command) {
        if let Some(s) = &self.social {
            s.send(c);
        }
    }
}

/// The versions shown side by side, in the user's order: the arranged ones that exist, with the page's own among them
/// (in front when it is not arranged); just the page's own when nothing is arranged.
fn arrange(list: &[String], known: impl Fn(&str) -> bool, page: &str) -> Vec<String> {
    let list: Vec<String> = list.iter().filter(|p| known(p)).cloned().collect();
    if list.is_empty() {
        vec![page.to_string()]
    } else if list.iter().any(|p| p == page) {
        list
    } else {
        std::iter::once(page.to_string()).chain(list).collect()
    }
}

/// The page moved from `from` to `to`: `to` takes `from`'s place in the arrangement, unless it is in it already.
fn take_place(list: &mut [String], from: &str, to: &str) -> bool {
    if list.iter().any(|p| p == to) {
        return false;
    }
    match list.iter().position(|p| p == from) {
        Some(i) => {
            list[i] = to.to_string();
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modify_install_shows_what_is_pending_and_starts_in_a_ticked_language() {
        let content = || {
            let tags = "Windows enUS text:Windows enUS speech:Windows deDE text:Windows deDE speech".to_string();
            let locales = ["enUS", "frFR", "deDE"].map(String::from).to_vec();
            Arc::new(Content { locales, packages: vec![], tags, version: String::new(), files: bnet_core::fresh::FileSizes { tags: vec![("speech".into(), 5)], sizes: vec![] } })
        };
        let mut game = Game { locale: Some("deDE".into()), speech: Some("enUS".into()), ..account_game("eu".into()) };
        let mut f = ModifyForm::default();
        f.fill(content(), &game);
        assert_eq!((f.languages.join(" ").as_str(), f.text.as_str(), f.speech.as_str()), ("enUS deDE", "deDE", "enUS"));
        assert_eq!(f.tags(&[]).unwrap(), content().tags, "nothing changed yet");
        f.toggle_language("frFR");
        f.toggle_language("deDE");
        assert_eq!((f.languages.join(" ").as_str(), f.text.as_str()), ("enUS frFR", "enUS"));
        f.toggle_language("enUS");
        f.toggle_language("frFR");
        assert_eq!((f.languages.join(" ").as_str(), f.speech.as_str()), ("frFR", "frFR"), "the last one stays");

        game.modify = f.tags(&[]);
        let mut again = ModifyForm::default();
        again.fill(content(), &game);
        assert_eq!(again.languages, ["frFR"], "picked before and not downloaded yet");

        let mut one = ModifyForm::default();
        one.fill(Arc::new(Content { files: bnet_core::fresh::FileSizes { tags: vec![], sizes: vec![] }, tags: "Windows enUS deDE".into(), locales: content().locales.clone(), packages: vec![], version: String::new() }), &game);
        assert_eq!((one.text.is_empty(), one.speech.as_str()), (false, ""), "text and speech are one, so there is one choice");

        // Only a language the user picked is saved, not the system's the window shows without one.
        let unset = account_game("eu".into());
        let saved = |game: &Game, pick: &dyn Fn(&mut ModifyForm)| {
            let (mut f, mut game) = (ModifyForm::default(), game.clone());
            f.fill(content(), &game);
            pick(&mut f);
            f.save_languages(&mut game);
            (game.locale, game.speech)
        };
        let some = |l: &str| Some(l.to_string());
        assert_eq!(saved(&unset, &|f| f.toggle_language("frFR")), (None, None));
        assert_eq!(saved(&unset, &|f| f.pick_language(false, 1)), (some("deDE"), None));
        assert_eq!(saved(&unset, &|f| f.pick_language(true, 1)), (None, some("deDE")));
        let picked = Game { locale: some("deDE"), speech: some("deDE"), ..unset.clone() };
        assert_eq!(saved(&picked, &|f| f.toggle_language("deDE")), (some("enUS"), some("enUS")), "the picked one is gone");
        let mut game = unset;
        one.fill(one.content.clone().unwrap(), &game);
        one.pick_language(false, 1);
        one.save_languages(&mut game);
        assert_eq!((game.locale, game.speech), (some("deDE"), some("deDE")), "one choice is for both");
    }

    #[test]
    fn the_order_of_versions_survives_switching_the_page() {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let known = |p: &str| p != "gone";
        let mut list = v(&["wow", "wowf", "wow_classic"]);
        assert_eq!(arrange(&list, known, "wowf"), v(&["wow", "wowf", "wow_classic"]), "the page's own version keeps its place");
        assert_eq!(arrange(&list, known, "wow_classic"), v(&["wow", "wowf", "wow_classic"]));
        assert_eq!(arrange(&list, known, "wowt"), v(&["wowt", "wow", "wowf", "wow_classic"]), "a version not arranged goes in front");
        assert_eq!(arrange(&v(&["gone", "wow"]), known, "wowf"), v(&["wowf", "wow"]), "versions that no longer exist are left out");
        assert_eq!(arrange(&[], known, "wow"), v(&["wow"]));
        // Switching to one that is not shown takes the old one's place; to one that is shown changes nothing.
        assert!(take_place(&mut list, "wowf", "wowt"));
        assert_eq!(list, v(&["wow", "wowt", "wow_classic"]));
        assert!(!take_place(&mut list, "wowt", "wow"));
        assert_eq!(list, v(&["wow", "wowt", "wow_classic"]));
        assert!(!take_place(&mut list, "wowf", "wow_beta"), "the old one was not shown");
    }

    #[test]
    fn progress_survives_a_byte_count_past_the_total() {
        // The download reported more bytes than the manifest listed; this used to underflow when computing the time left.
        let flow = Flow::default();
        let (frac, text) = progress_line(297 << 20, 260 << 20, Some(5e6), &flow);
        assert_eq!(frac, 1.0);
        assert!(text.starts_with("100%") && text.contains("0s left"), "{text}");
        let (frac, text) = progress_line(0, 0, None, &flow);
        assert_eq!(frac, 0.0);
        assert!(text.contains("..."));
        let (frac, text) = progress_line(50, 200, Some(25.0), &flow);
        assert_eq!(frac, 0.25);
        assert!(text.contains("6s left"), "{text}");
    }

    #[test]
    fn speeds_average_over_pauses() {
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        assert_eq!(speeds(&VecDeque::new()), None);
        assert_eq!(speeds(&[(at(0), 0, 0), (at(1), 500, 500)].into()), None, "too short to tell");
        // Nothing arrived in the last five seconds.
        assert_eq!(speeds(&[(at(0), 100, 0), (at(5), 1100, 900), (at(10), 1100, 1000)].into()), Some((100.0, 100.0)));
    }

    #[test]
    fn only_a_version_of_the_same_game_goes_next_to_it() {
        let mut f = AddForm { sibling: Some(("wow_classic".into(), "/games/wow".into())), product: "wow_classic".into(), ..Default::default() };
        assert_eq!(f.sibling_root(), Some(Path::new("/games/wow")));
        f.product = "fenris".into();
        assert_eq!(f.sibling_root(), None, "another game was picked");
        f.product = "wow".into();
        assert_eq!(f.sibling_root(), Some(Path::new("/games/wow")));
    }

    #[test]
    fn time_left_has_the_files_written_after_the_download() {
        // 100 bytes a second to the disk, whatever the network does.
        let flow = Flow { written: 1000, writing: Duration::from_secs(10), files_left: 300, ..Default::default() };
        assert_eq!(time_left(500, Some(50.0), &flow), Some(13.0));
        assert_eq!(time_left(0, None, &flow), Some(3.0), "only the files are left");
        assert_eq!(time_left(500, None, &flow), None);
        assert_eq!(time_left(0, None, &Flow { files_left: 300, ..Default::default() }), None, "the disk has not shown a speed yet");
    }
}
