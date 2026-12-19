use slint::ComponentHandle;
use bnr_core::config::{AfterLaunch, Config, Game, Launcher, config_path};
use bnr_core::install::{Install, find_installs};
use bnr_core::throttle::RateLimiter;
use bnr_core::update::{self, Event, Options};
use bnr_core::social::{self, Social};
use bnr_core::{launch, login};
use crate::chat::Chats;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const PRODUCTS: &[&str] = &["wow", "wow_classic", "wow_classic_era", "wowt", "wowxptr", "wow_beta"];

pub(crate) enum Msg {
    Status(String, Result<update::Status, String>),
    Progress(String, usize, usize, u64, u64),
    UpdateDone(String, Result<(), String>),
    Started,
    Exited(String, Result<String, String>),
    LoginDone(String, Result<(), String>),
    WindowFailed(String),
    Account(String, Result<Option<String>, String>),
    Icon(String, Option<crate::icons::RawIcon>),
    Avatar(u32, Option<crate::icons::RawIcon>),
    Web(crate::web::WebEvent),
    News(Result<Vec<crate::news::Article>, String>),
    NewsImage(String, Option<crate::icons::RawIcon>),
    Article(String, Result<Vec<crate::news::Block>, String>),
    Gifts(Result<usize, String>),
    ArticleImage(String, Option<crate::icons::RawIcon>),
    Lookup(String, Result<(), String>),
    NotInstalled(String),
    InstallInfo(String, Result<bnr_core::fresh::ProductInfo, String>),
    SocialCreds(Result<social::Credentials, String>),
    Social(social::Event),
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

#[derive(Default)]
pub(crate) struct GameState {
    pub(crate) check: Check,
    pub(crate) updating: Option<Arc<AtomicBool>>,
    pub(crate) progress: Option<(usize, usize, u64, u64)>,
    pub(crate) samples: VecDeque<(Instant, u64)>,
    pub(crate) running: bool,
    /// Current WoW license, once the helper has read it.
    pub(crate) account: Option<Option<String>>,
    pub(crate) account_busy: bool,
    /// A lookup failed; don't retry until something changes (login, refresh button).
    pub(crate) account_failed: bool,
    /// Asking the game service for the BattleTag and the license list.
    pub(crate) lookup_busy: bool,
    pub(crate) lookup_tried: bool,
    pub(crate) stopping: bool,
}

#[derive(Default)]
pub(crate) struct AddForm {
    pub(crate) name: String,
    pub(crate) root: String,
    pub(crate) product: String,
    pub(crate) region: String,
    pub(crate) prefix: String,
    pub(crate) detected: Vec<PathBuf>,
    /// The product's own configuration, once fetched (install mode).
    pub(crate) info: Option<bnr_core::fresh::ProductInfo>,
    pub(crate) info_busy: bool,
    /// The dialog's locale/package/folder fields already show `info`.
    pub(crate) info_applied: std::cell::Cell<bool>,
}

pub(crate) struct InstallRequest {
    pub(crate) product: String,
    pub(crate) locale: String,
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
    pub(crate) runtimes: Vec<bnr_proton::Runtime>,
    pub(crate) add: Option<AddForm>,
    pub(crate) login: Option<LoginForm>,
    pub(crate) settings: Option<Tab>,
    pub(crate) error: Option<String>,
    pub(crate) limiter: Arc<RateLimiter>,
    pub(crate) icons: HashMap<String, slint::Image>,
    pub(crate) icon_requested: HashSet<String>,
    pub(crate) chat: Chats,
    pub(crate) social: Option<Social>,
    /// Credentials for the chat connection are being prepared.
    pub(crate) social_busy: bool,
    pub(crate) chat_filter: String,
    pub(crate) pop_filter: String,
    /// Games waiting for the chat connection to make their login token: name, the game's program code, since when, why.
    pub(crate) token_wait: Vec<(String, u64, Instant, Wanted)>,
    /// Sidebar groups folded shut.
    pub(crate) collapsed: HashSet<String>,
    /// The game whose settings are open in the settings dialog.
    pub(crate) gs_open: Option<String>,
    pub(crate) tray: Option<crate::tray::TrayHandle>,
    tray_rx: Receiver<crate::tray::TrayEvent>,
    tray_favorites: Vec<(String, String)>,
    avatar_tx: Option<tokio::sync::mpsc::UnboundedSender<u32>>,
    pub(crate) avatar_images: HashMap<u32, slint::Image>,
    avatar_asked: HashSet<u32>,
    pub(crate) news: Vec<NewsEntry>,
    pub(crate) news_note: String,
    news_busy: bool,
    web: Option<crate::web::WebProc>,
    web_frames: crate::web::FrameSlot,
    /// Who is waiting for a login ticket the service was asked to make. Tickets work once, so each sign-in gets its own.
    ticket_wants: std::collections::VecDeque<TicketFor>,
    /// A ticket for the web helper's start, never shown or logged.
    web_ticket: Option<social::Secret>,
    /// The running web helper was given a ticket to sign in with.
    web_has_ticket: bool,
    /// What the web view shows now.
    web_ctx: Option<WebCtx>,
    /// A news article is open in the web view.
    pub(crate) article_open: bool,
    /// The article being read, drawn natively.
    article_url: Option<String>,
    pub(crate) article_title: String,
    pub(crate) article_note: String,
    pub(crate) article_blocks: Vec<BlockEntry>,
    pub(crate) article_version: u64,
    shop_url: Option<String>,
    pub(crate) web_url: String,
    pub(crate) web_loading: bool,
    pub(crate) web_nav: (bool, bool),
    /// Size of the view in points, and the screen scale.
    web_size: (f32, f32, f32),
    web_idle_since: Option<Instant>,
    web_started: bool,
    /// The helper draws into a window of its own that is moved into ours.
    pub(crate) web_embedded: bool,
    web_xid: Option<u32>,
    embed: Option<crate::embed::Embedded>,
    /// Where the page area is, in the window's logical pixels.
    pub(crate) web_geom: Option<(f32, f32, f32, f32)>,
    embed_show: bool,
    window_tuned: bool,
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
    /// Bumped whenever the news list changes, so the window only rebuilds it then.
    pub(crate) news_version: u64,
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
    Gifts,
}

pub(crate) struct BlockEntry {
    pub(crate) block: crate::news::Block,
    pub(crate) image: Option<slint::Image>,
}

pub(crate) struct NewsEntry {
    pub(crate) article: crate::news::Article,
    pub(crate) image: Option<slint::Image>,
}

pub(crate) fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bnr")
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

#[derive(Clone, Copy)]
pub(crate) enum Wanted {
    Play,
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
    let icon = crate::desktop::icon_path().map_or_else(|| "bnr".to_string(), |p| p.display().to_string());
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=Battle.net", "--hint=string:desktop-entry:bnr", &format!("--icon={icon}"), "--category=im.received", "--", from, &body])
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
        _ => return,
    };
    login::note_chat(&line);
}

/// Runs background work, turning a panic into an error the window can show instead of a silently dead job.
fn guarded(f: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(anyhow::anyhow!("internal error, details are in {}", state_dir().join("crash.log").display())))
}

/// Fraction done and the status line of a download; tolerant of a byte count past the total.
pub(crate) fn progress_line(done: u64, total: u64, speed: Option<f64>) -> (f32, String) {
    let done = done.min(total);
    let frac = if total == 0 { 0.0 } else { done as f32 / total as f32 };
    let rate = speed.map(|s| format!("{}/s", human_bytes(s))).unwrap_or_else(|| "...".into());
    let eta = speed.filter(|s| *s > 1.0).map(|s| format!(" - {} left", human_eta((total - done) as f64 / s))).unwrap_or_default();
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
        let (cfg, error) = match Config::load(&cfg_path) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(format!("{e:#}"))),
        };
        let mut app = Self {
            selected: None,
            limiter: RateLimiter::new(cfg.settings.effective_limit(false)),
            cfg,
            cfg_path,
            states: HashMap::new(),
            tx: Arc::new(Mutex::new(tx)),
            rx,
            win,
            runtimes: bnr_proton::discover_runtimes(),
            add: None,
            login: None,
            settings: None,
            error,
            icons: HashMap::new(),
            icon_requested: HashSet::new(),
            chat: Chats::default(),
            social: None,
            social_busy: false,
            chat_filter: String::new(),
            pop_filter: String::new(),
            token_wait: Vec::new(),
            collapsed: HashSet::new(),
            gs_open: None,
            tray,
            tray_rx,
            tray_favorites: vec![],
            avatar_tx: None,
            avatar_images: HashMap::new(),
            avatar_asked: HashSet::new(),
            news: vec![],
            news_note: String::new(),
            news_busy: false,
            web: None,
            web_frames: Default::default(),
            ticket_wants: Default::default(),
            web_ticket: None,
            web_has_ticket: false,
            web_ctx: None,
            article_open: false,
            article_url: None,
            article_title: String::new(),
            article_note: String::new(),
            article_blocks: vec![],
            article_version: 0,
            shop_url: None,
            web_url: String::new(),
            web_loading: false,
            web_nav: (false, false),
            web_size: (0.0, 0.0, 1.0),
            web_idle_since: None,
            web_started: false,
            web_embedded: false,
            web_xid: None,
            embed: None,
            web_geom: None,
            embed_show: false,
            window_tuned: false,
            picker: None,
            avatar_wait: None,
            diag_due: None,
            gifts: None,
            gifts_due: None,
            gifts_busy: false,
            news_version: 0,
        };
        let send = app.sender();
        app.avatar_tx = Some(crate::avatars::spawn(move |id, icon| send(Msg::Avatar(id, icon))));
        app.selected = app.ordered_games().first().cloned();
        for name in app.cfg.games.keys().cloned().collect::<Vec<_>>() {
            app.check(&name);
        }
        app
    }

    pub(crate) fn sender(&self) -> impl Fn(Msg) + Send + Sync + 'static + use<> {
        let tx = self.tx.clone();
        move |m| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(m);
            }
        }
    }

    pub(crate) fn save(&mut self) {
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.error = Some(format!("saving config: {e:#}"));
        }
    }

    pub(crate) fn check(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        self.states.entry(name.into()).or_default().check = Check::Checking;
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            let finished = Install::open(&game.root).ok().and_then(|i| i.info.product(&game.product).map(|r| !r.build_key.is_empty()));
            if finished != Some(true) {
                send(Msg::NotInstalled(name));
                return;
            }
            let r = (|| -> anyhow::Result<update::Status> {
                let inst = Install::open(&game.root)?;
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                rt.block_on(update::status(&inst, &game))
            })();
            send(Msg::Status(name, r.map_err(|e| format!("{e:#}"))));
        });
    }

    pub(crate) fn start_update(&mut self, name: &str, force: bool, dry_run: bool) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let st = self.states.entry(name.into()).or_default();
        let cancel = Arc::new(AtomicBool::new(false));
        st.updating = Some(cancel.clone());
        st.progress = None;
        st.samples.clear();
        let limiter = self.limiter.clone();
        let send = Arc::new(self.sender());
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = guarded(|| {
                let inst = Install::open(&game.root)?;
                let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
                let opts = Options { dry_run, force, concurrency: 16, cancel, limiter };
                let (s, n) = (send.clone(), name.clone());
                let rep = move |e: Event| match e {
                    Event::Log(_) => {}
                    Event::Progress { done, total, bytes_done, bytes_total } => s(Msg::Progress(n.clone(), done, total, bytes_done, bytes_total)),
                };
                rt.block_on(update::update(&inst, &game, &opts, &rep))
            });
            send(Msg::UpdateDone(name, r.map_err(|e| format!("{e:#}"))));
        });
    }

    pub(crate) fn play(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let st = self.states.entry(name.into()).or_default();
        st.running = true;
        // The service wants a fresh login token for each start. The chat connection can make it, which avoids a
        // second sign-in (that is what the service asks security checks of).
        let online = game.uses_launcher_login() && matches!(self.chat.link, crate::chat::Link::Online) && self.social.is_some();
        if let (true, Ok(key)) = (online, login::launch_key(&game)) {
            let title = bnr_core::bgs::program_code(&key);
            self.token_wait.push((name.to_string(), title, Instant::now(), Wanted::Play));
            self.chat_send(social::Command::GameToken { title });
            return;
        }
        self.launch(name, None);
    }

    /// Starts the game, with a login token the chat connection just made or, without one, a new sign-in for it.
    fn launch(&mut self, name: &str, minted: Option<social::Secret>) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let log_dir = state_dir();
        let log_path = log_dir.join(format!("{name}.log"));
        let _ = std::fs::create_dir_all(&log_dir);
        let send = Arc::new(self.sender());
        let name = name.to_string();
        std::thread::spawn(move || {
            let fresh = match &minted {
                Some(t) => login::store_minted_game_login(&game, &name, t.expose()),
                None => login::prepare_launch(&game, &name),
            };
            if let Err(e) = fresh {
                login::note_chat(&format!("no fresh game login, using the saved one: {e:#}"));
            }
            let child = launch::start(&game, &[], Some(&log_path));
            let r = match child {
                Ok(mut c) => {
                    send(Msg::Started);
                    c.wait().map(|s| format!("{s}, log: {}", log_path.display())).map_err(|e| e.to_string())
                }
                Err(e) => Err(format!("{e:#}")),
            };
            send(Msg::Exited(name, r));
        });
    }

    /// Loads each game's icon (and the Battle.net one) from its executable, off the UI thread.
    pub(crate) fn request_icons(&mut self) {
        let mut wanted: Vec<(String, PathBuf)> = Vec::new();
        for (n, g) in &self.cfg.games {
            if let Some(exe) = Install::open(&g.root).ok().and_then(|i| i.game_dir(&g.product)).and_then(|d| launch::find_exe(&d, &g.product, g.exe.as_deref()).ok()) {
                wanted.push((format!("game:{n}"), exe));
            }
            if let Some(exe) = g.prefix.as_deref().and_then(launch::battlenet_exe) {
                wanted.push(("app".into(), exe));
            }
        }
        for (key, exe) in wanted {
            if self.icon_requested.insert(key.clone()) {
                let send = self.sender();
                std::thread::spawn(move || {
                    let full = crate::icons::exe_icon(&exe);
                    if key == "app" {
                        // The small copy is for the title bar, the full one for the window, tray and desktop entry.
                        send(Msg::Icon("app-large".into(), full.as_ref().map(|i| i.fit(256))));
                        send(Msg::Icon(key, full.map(|i| i.fit(64))));
                    } else {
                        send(Msg::Icon(key, full.map(|i| i.fit(96))));
                    }
                });
            }
        }
    }

    pub(crate) fn stop_game(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        self.states.entry(name.into()).or_default().stopping = true;
        std::thread::spawn(move || {
            let _ = launch::stop_game(&game, Duration::from_secs(8));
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
        self.states.values().any(|s| s.running) || self.cfg.games.values().any(launch::game_running_for)
    }

    /// Acts on what the tray asked for and keeps its favorites list current.
    pub(crate) fn poll_tray(&mut self) {
        while let Ok(e) = self.tray_rx.try_recv() {
            match e {
                crate::tray::TrayEvent::Show => self.show_window(),
                crate::tray::TrayEvent::Play(name) => self.tray_play(&name),
                crate::tray::TrayEvent::CheckUpdates => {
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
            if favs != self.tray_favorites {
                t.set_favorites(favs.clone());
                self.tray_favorites = favs;
            }
        }
    }

    /// Starts a favorite game from the tray: the same thing the Play button would do.
    fn tray_play(&mut self, name: &str) {
        let Some(st) = self.states.get(name) else { return };
        if st.running || st.updating.is_some() {
            return;
        }
        match &st.check {
            Check::Done(s) if !s.up_to_date => self.start_update(name, false, false),
            Check::NotInstalled => {}
            _ => self.play(name),
        }
    }

    pub(crate) fn show_window(&self) {
        use slint::winit_030::WinitWindowAccessor;
        if let Some(w) = self.win.upgrade() {
            let _ = w.show();
            w.window().set_minimized(false);
            w.window().with_winit_window(|ww| ww.focus_window());
        }
    }

    /// Sets the Battle.net icon on the window, the tray and the desktop entry once it has been read.
    fn app_icon_ready(&mut self, icon: crate::icons::RawIcon) {
        use slint::winit_030::{WinitWindowAccessor, winit};
        if let (Some(w), Ok(i)) = (self.win.upgrade(), winit::window::Icon::from_rgba(icon.rgba.clone(), icon.w, icon.h)) {
            w.window().with_winit_window(|ww| ww.set_window_icon(Some(i)));
        }
        if let Some(t) = &self.tray {
            t.set_icon(&icon);
        }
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
            None => self.error = Some("The list of avatars has not been downloaded yet, try again in a moment".into()),
        }
    }

    /// Asks the service to switch to an avatar; the change is only believed once the account's own presence shows it.
    pub(crate) fn pick_avatar(&mut self, id: u32) {
        self.picker = None;
        self.chat_send(social::Command::SetAvatar { id });
        self.avatar_wait = Some((id, Instant::now() + Duration::from_secs(8)));
    }

    /// Reads the news in the language of the main game's region, then fetches the pictures.
    pub(crate) fn load_news(&mut self) {
        if self.news_busy || self.avatar_tx.is_none() {
            return;
        }
        self.news_busy = true;
        self.news_note = "Loading the news...".into();
        self.news_version += 1;
        let region = self.cfg.settings_of("wow").region;
        let send = Arc::new(self.sender());
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() else { return };
            rt.block_on(async move {
                let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().unwrap_or_default();
                match crate::news::fetch(&client, &region).await {
                    Err(e) => send(Msg::News(Err(format!("Could not load the news: {e:#}")))),
                    Ok(list) => {
                        let urls: Vec<String> = list.iter().map(|a| a.image.clone()).filter(|u| !u.is_empty()).collect();
                        send(Msg::News(Ok(list)));
                        let mut tasks = Vec::new();
                        for url in urls {
                            let (client, send) = (client.clone(), send.clone());
                            tasks.push(tokio::spawn(async move {
                                // The site resizes on request.
                                let sized = format!("{url}?imwidth=456");
                                let icon = async { crate::avatars::decode(&client.get(&sized).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?, 456) }.await;
                                send(Msg::NewsImage(url, icon));
                            }));
                        }
                        for t in tasks {
                            let _ = t.await;
                        }
                    }
                }
            });
        });
    }

    /// The web view follows the page the launcher is on: started when the shop or an article is shown, stopped a while
    /// after both are left.
    pub(crate) fn web_wanted(&mut self, want: Option<WebCtx>) {
        let Some(ctx) = want else {
            let since = *self.web_idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(30) {
                self.forget_web();
                self.web_started = false;
            }
            return;
        };
        self.web_idle_since = None;
        let url = match ctx {
            WebCtx::Shop => self.shop_url.clone().unwrap_or_else(|| self.shop_home()),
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
        crate::gifts::host(&self.cfg.settings_of("wow").region).map(|h| format!("https://{h}/?locale=en-us")).unwrap_or_default()
    }

    /// Asks the service for a login ticket for a web sign-in; it arrives as the next app login token.
    fn want_ticket(&mut self, why: TicketFor) -> bool {
        let Some(social) = self.social.as_ref().filter(|_| matches!(self.chat.link, crate::chat::Link::Online)) else { return false };
        if self.ticket_wants.contains(&why) {
            return true;
        }
        self.ticket_wants.push_back(why);
        social.send(social::Command::GameToken { title: bnr_core::bgs::program_code("App") });
        true
    }

    fn ticket_arrived(&mut self, ticket: social::Secret) {
        match self.ticket_wants.pop_front() {
            Some(TicketFor::Gifts) => {
                let (region, send) = (self.cfg.settings_of("wow").region, self.sender());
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

    /// Looks at the gift inventory in the background.
    pub(crate) fn refresh_gifts(&mut self) {
        if self.gifts_busy {
            return;
        }
        if self.want_ticket(TicketFor::Gifts) {
            self.gifts_busy = true;
        }
    }

    pub(crate) fn shop_home(&self) -> String {
        let region = self.cfg.settings_of("wow").region.to_lowercase();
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
        // Under X11 the page gets a window of its own inside ours (smooth, drawn by the graphics card); otherwise pictures are streamed.
        let embed = crate::x11_embed();
        match crate::web::WebProc::spawn(&helper, url, ticket.as_ref().map(social::Secret::expose), &profile, embed, self.web_frames.clone(), move |e| send(Msg::Web(e))) {
            Ok(p) => {
                let (w, h, s) = self.web_size;
                if w > 0.0 {
                    p.command(format!("size {} {} {s}", (w * s) as i32, (h * s) as i32));
                }
                self.web = Some(p);
                self.web_has_ticket = ticket.is_some();
                self.web_embedded = embed;
                self.web_ctx = Some(ctx);
                self.web_started = true;
            }
            Err(e) => login::note_chat(&format!("could not start the web view: {e}")),
        }
    }

    fn forget_web(&mut self) {
        self.web = None;
        self.web_ctx = None;
        self.web_xid = None;
        self.embed = None;
        self.web_embedded = false;
    }

    /// Keeps the helper's window where the page area is, and out of the way while something is drawn over it.
    pub(crate) fn embed_tick(&mut self, show: bool) {
        let (Some(xid), Some(win)) = (self.web_xid, self.win.upgrade()) else { return };
        use slint::winit_030::WinitWindowAccessor;
        if self.embed.is_none() {
            let Some(parent) = win.window().with_winit_window(crate::embed::x11_window_of).flatten() else { return };
            match crate::embed::Embedded::attach(parent, xid) {
                Ok(e) => {
                    self.embed = Some(e);
                    self.web_command("show".into());
                }
                Err(e) => {
                    login::note_chat(&format!("web view: {e:#}"));
                    self.web_xid = None;
                    return;
                }
            }
        }
        self.embed_show = show;
        self.embed_place();
    }

    /// Once the window exists: its exposed parts take the app's colour while it is resized, instead of black.
    pub(crate) fn tune_window(&mut self) {
        if self.window_tuned || !crate::x11_embed() {
            return;
        }
        use slint::winit_030::WinitWindowAccessor;
        let Some(win) = self.win.upgrade() else { return };
        if let Some(id) = win.window().with_winit_window(crate::embed::x11_window_of).flatten() {
            self.window_tuned = true;
            if let Err(e) = crate::embed::set_background(id, 0xff0e1117) {
                login::note_chat(&format!("window: {e:#}"));
            }
        }
    }

    /// Moves the page window to the page area. Called as soon as the area changes, so the two never disagree for a frame.
    pub(crate) fn embed_place(&mut self) {
        let Some(win) = self.win.upgrade() else { return };
        let scale = win.window().scale_factor();
        let (Some(e), Some((x, y, w, h))) = (self.embed.as_mut(), self.web_geom) else { return };
        let rect = ((x * scale).round() as i32, (y * scale).round() as i32, (w * scale).round() as u32, (h * scale).round() as u32);
        let was = e.visible();
        if let Err(err) = e.set(rect, self.embed_show && w > 1.0 && h > 1.0) {
            login::note_chat(&format!("web view: {err:#}"));
        }
        if was != e.visible() {
            // Whatever the page window covered was never repainted under it; changing the pane's colour makes the window redraw it.
            let web = win.global::<crate::Web>();
            web.set_flip(!web.get_flip());
        }
    }

    pub(crate) fn web_resized(&mut self, w: f32, h: f32, scale: f32) {
        self.web_size = (w, h, scale);
        // The embedded page window is resized by the launcher itself and follows through the window system.
        if let (Some(p), true, false) = (&self.web, w > 0.0 && h > 0.0, self.web_embedded) {
            p.command(format!("size {} {} {scale}", (w * scale) as i32, (h * scale) as i32));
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

    /// Shows an article of the news site, read and drawn by the launcher.
    pub(crate) fn open_article(&mut self, url: &str, title: &str) {
        if !url.starts_with("https://news.blizzard.com/") {
            return;
        }
        self.article_url = Some(url.to_string());
        self.article_open = true;
        self.article_title = title.to_string();
        self.article_note = "Loading the article...".into();
        self.article_blocks.clear();
        self.article_version += 1;
        let (url, send) = (url.to_string(), Arc::new(self.sender()));
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() else { return };
            rt.block_on(async move {
                let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().unwrap_or_default();
                match crate::news::fetch_body(&client, &url).await {
                    Err(e) => send(Msg::Article(url, Err(format!("Could not load the article: {e:#}")))),
                    Ok(blocks) => {
                        let pictures: Vec<String> = blocks.iter().filter_map(|b| if let crate::news::Block::Image(u) = b { Some(u.clone()) } else { None }).collect();
                        send(Msg::Article(url.clone(), Ok(blocks)));
                        let mut tasks = Vec::new();
                        for pic in pictures {
                            let (client, send, url) = (client.clone(), send.clone(), url.clone());
                            tasks.push(tokio::spawn(async move {
                                let sized = if pic.contains("akamaized.net") { format!("{pic}?imwidth=900") } else { pic.clone() };
                                let icon = async { crate::avatars::decode(&client.get(&sized).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?, 900) }.await;
                                send(Msg::ArticleImage(format!("{url}\n{pic}"), icon));
                            }));
                        }
                        for t in tasks {
                            let _ = t.await;
                        }
                    }
                }
            });
        });
    }

    pub(crate) fn current_web_url(&self) -> Option<String> {
        Some(self.web_url.clone()).filter(|u| u.starts_with("https://"))
    }

    /// Opens the shop in a window of its own with the saved login's cookies.
    pub(crate) fn open_shop(&self) {
        let region = self.cfg.settings_of("wow").region;
        if let Err(e) = login::open_web_window(&format!("https://{}.shop.battle.net/", if region.eq_ignore_ascii_case("cn") { "us" } else { &region }), "Battle.net Shop") {
            login::note_chat(&format!("could not open the shop window: {e:#}"));
            login::open_browser(&format!("https://{}.shop.battle.net/", region.to_lowercase()));
        }
    }

    /// One of the friend options (the menu of a row or of a conversation).
    pub(crate) fn friend_action(&mut self, id: u64, action: &str) {
        match action {
            "favorite" => self.chat_send(social::Command::SetFavorite { id, on: true }),
            "unfavorite" => self.chat_send(social::Command::SetFavorite { id, on: false }),
            "realid" => self.chat_send(social::Command::RealId { id }),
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
            (bnr_core::catalog::product_order(bnr_core::catalog::family_id(p)), bnr_core::catalog::product_order(p), n.clone())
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

    /// Who is logged in for this game; one login covers every game.
    pub(crate) fn account(&self, name: &str) -> Option<login::Saved> {
        self.cfg.games.get(name).and_then(|g| login::account_login(g, name))
    }

    pub(crate) fn start_lookup(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let logged_in = self.account(name).is_some();
        let st = self.states.entry(name.into()).or_default();
        if st.lookup_busy || !logged_in {
            return;
        }
        st.lookup_busy = true;
        st.lookup_tried = true;
        // A second app sign-in would push the chat connection off; ask it for the game login instead.
        let online = matches!(self.chat.link, crate::chat::Link::Online) && self.social.is_some();
        if let (true, Ok(key)) = (online, login::launch_key(&game)) {
            let title = bnr_core::bgs::program_code(&key);
            self.token_wait.push((name.to_string(), title, Instant::now(), Wanted::Lookup));
            self.chat_send(social::Command::GameToken { title });
            return;
        }
        self.token_ready(name, Wanted::Lookup, None);
    }

    /// The chat connection made the game's login token (or did not in time): carry on with what was waiting for it.
    fn token_ready(&mut self, name: &str, wanted: Wanted, minted: Option<social::Secret>) {
        match wanted {
            Wanted::Play => self.launch(name, minted),
            Wanted::Lookup => {
                let Some(game) = self.cfg.games.get(name).cloned() else { return };
                let send = self.sender();
                let name = name.to_string();
                std::thread::spawn(move || {
                    if let Some(t) = &minted {
                        let _ = login::store_minted_game_login(&game, &name, t.expose());
                    }
                    let r = login::lookup_account(&game, &name).map(|_| ()).map_err(|e| format!("{e:#}"));
                    send(Msg::Lookup(name, r));
                });
            }
        }
    }

    pub(crate) fn refresh_account(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let logged_in = self.account(name).is_some();
        let st = self.states.entry(name.into()).or_default();
        if st.account_busy || st.account.is_some() || st.account_failed || !logged_in {
            return;
        }
        st.account_busy = true;
        let send = self.sender();
        let name = name.to_string();
        std::thread::spawn(move || {
            send(Msg::Account(name, login::game_account(&game).map_err(|e| format!("{e:#}"))));
        });
    }

    pub(crate) fn set_account(&mut self, name: &str, account: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        self.states.entry(name.into()).or_default().account_busy = true;
        let send = self.sender();
        let (name, account) = (name.to_string(), account.to_string());
        std::thread::spawn(move || {
            let r = login::set_game_account(&game, &account).map(|_| Some(account)).map_err(|e| format!("{e:#}"));
            send(Msg::Account(name, r));
        });
    }

    pub(crate) fn drain(&mut self) -> bool {
        let mut any = false;
        let mut frame: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> = None;
        // Chat did not answer in time: make the login with a sign-in of its own.
        for (name, _, _, wanted) in take_where(&mut self.token_wait, |w| w.2.elapsed() > Duration::from_secs(20)) {
            self.token_ready(&name, wanted, None);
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
        if self.diag_due.is_some_and(|t| Instant::now() >= t) {
            self.diag_due = None;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
            login::note_chat(&self.chat.summary(now));
        }
        while let Ok(m) = self.rx.try_recv() {
            any = true;
            match m {
                Msg::Status(n, r) => {
                    let outdated = matches!(&r, Ok(s) if !s.up_to_date);
                    self.states.entry(n.clone()).or_default().check = match r {
                        Ok(s) => Check::Done(s),
                        Err(e) => Check::Failed(e),
                    };
                    let busy = self.states.values().any(|s| s.updating.is_some() || s.running);
                    if outdated && self.cfg.settings.auto_update && !busy {
                        self.start_update(&n, false, false);
                    }
                }
                Msg::Progress(n, d, t, bd, bt) => {
                    let st = self.states.entry(n).or_default();
                    st.progress = Some((d, t, bd, bt));
                    if bt > 0 {
                        let now = Instant::now();
                        st.samples.push_back((now, bd));
                        while st.samples.front().is_some_and(|(t0, _)| now.duration_since(*t0) > Duration::from_secs(5)) {
                            st.samples.pop_front();
                        }
                    }
                }
                Msg::UpdateDone(n, r) => {
                    let st = self.states.entry(n.clone()).or_default();
                    st.updating = None;
                    st.progress = None;
                    if let Err(e) = r && e != "cancelled" {
                        self.error = Some(e);
                    }
                    self.check(&n);
                }
                Msg::Started => match self.cfg.settings.after_launch {
                    AfterLaunch::Keep => {}
                    AfterLaunch::Minimize => {
                        if let Some(w) = self.win.upgrade() {
                            slint::ComponentHandle::window(&w).set_minimized(true);
                        }
                    }
                    AfterLaunch::Close => {
                        let _ = slint::quit_event_loop();
                    }
                },
                Msg::LoginDone(n, r) => match r {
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
                            self.start_social();
                        } else {
                            // Logged out: one login covers chat too.
                            self.social = None;
                            self.chat = Chats::default();
                        }
                        self.chat.dirty = true;
                    }
                    Err(e) => {
                        if let Some(f) = &mut self.login {
                            f.busy = false;
                            f.error = Some(e);
                        } else {
                            self.error = Some(e);
                        }
                    }
                },
                Msg::WindowFailed(e) => {
                    if let Some(f) = &mut self.login {
                        f.window = false;
                        f.error = Some(e);
                        login::open_browser(&f.url);
                    }
                }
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
                            self.error = Some(e);
                        }
                    }
                }
                Msg::Web(e) => match e {
                    crate::web::WebEvent::FrameReady => frame = self.web_frames.lock().ok().and_then(|mut s| s.take()),
                    crate::web::WebEvent::Ignored => {}
                    crate::web::WebEvent::Url(u) => {
                        match self.web_ctx {
                            Some(WebCtx::Shop) => self.shop_url = Some(u.clone()).filter(|u| u.contains("shop.battle.net")),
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
                    crate::web::WebEvent::Xid(x) => self.web_xid = Some(x),
                },
                Msg::Avatar(id, img) => {
                    if let Some(img) = img {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        self.avatar_images.insert(id, slint::Image::from_rgba8(buf));
                        self.chat.dirty = true;
                    }
                }
                Msg::News(r) => {
                    self.news_busy = false;
                    self.news_version += 1;
                    match r {
                        Ok(list) => {
                            self.news_note.clear();
                            self.news = list.into_iter().map(|article| NewsEntry { article, image: None }).collect();
                        }
                        Err(e) => self.news_note = e,
                    }
                }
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
                Msg::Article(url, r) => {
                    if self.article_url.as_deref() != Some(url.as_str()) {
                        continue;
                    }
                    self.article_version += 1;
                    match r {
                        Ok(blocks) => {
                            self.article_note.clear();
                            self.article_blocks = blocks.into_iter().map(|block| BlockEntry { block, image: None }).collect();
                        }
                        Err(e) => self.article_note = e,
                    }
                }
                Msg::ArticleImage(key, img) => {
                    let Some((url, pic)) = key.split_once('\n') else { continue };
                    if let (Some(img), true) = (img, self.article_url.as_deref() == Some(url)) {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        let image = slint::Image::from_rgba8(buf);
                        for e in self.article_blocks.iter_mut().filter(|e| matches!(&e.block, crate::news::Block::Image(u) if u == pic)) {
                            e.image = Some(image.clone());
                        }
                        self.article_version += 1;
                    }
                }
                Msg::NewsImage(url, img) => {
                    if let Some(img) = img {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        let image = slint::Image::from_rgba8(buf);
                        for e in self.news.iter_mut().filter(|e| e.article.image == url) {
                            e.image = Some(image.clone());
                        }
                        self.news_version += 1;
                    }
                }
                Msg::Icon(key, img) => {
                    if let Some(img) = img {
                        if key == "app-large" {
                            self.app_icon_ready(img);
                            continue;
                        }
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&img.rgba, img.w, img.h);
                        self.icons.insert(key, slint::Image::from_rgba8(buf));
                    }
                }
                Msg::Lookup(n, r) => {
                    let st = self.states.entry(n).or_default();
                    st.lookup_busy = false;
                    if let Err(e) = r {
                        self.error = Some(e);
                    }
                }
                Msg::NotInstalled(n) => self.states.entry(n).or_default().check = Check::NotInstalled,
                Msg::InstallInfo(product, r) => {
                    if let Some(f) = self.add.as_mut().filter(|f| f.product == product) {
                        match r {
                            Ok(info) => f.info = Some(info),
                            Err(e) => self.error = Some(e),
                        }
                        f.info_busy = false;
                    }
                }
                Msg::SocialCreds(r) => {
                    self.social_busy = false;
                    match r {
                        Ok(c) => {
                            let send = self.sender();
                            self.social = Some(Social::start(c, move |e| send(Msg::Social(e))));
                        }
                        Err(e) => self.chat.link = crate::chat::Link::Offline { reason: e, retrying: false },
                    }
                    self.chat.dirty = true;
                }
                Msg::Social(e) => {
                    // A refused login ends the connection for good; drop it so the button can start a new one.
                    if matches!(e, social::Event::Offline { retrying: false, .. }) {
                        self.social = None;
                    }
                    if matches!(e, social::Event::Offline { .. }) {
                        self.ticket_wants.clear();
                        self.gifts_busy = false;
                    }
                    if let social::Event::Failed(m) = &e {
                        self.error = Some(m.clone());
                    }
                    // A fresh app login from the service replaces the saved one; a game login starts the game waiting for it.
                    if let social::Event::GameToken { title, token } = &e {
                        if *title == bnr_core::bgs::program_code("App") {
                            // Asked for as a sign-in ticket, it is used up by that; otherwise it is the saved login.
                            if !self.ticket_wants.is_empty() {
                                if let Ok(t) = token {
                                    self.ticket_arrived(t.clone());
                                } else if self.ticket_wants.pop_front() == Some(TicketFor::Gifts) {
                                    self.gifts_busy = false;
                                }
                            } else if let (Ok(t), Some(region)) = (token, self.chat_region()) {
                                let _ = login::save_chat_token(&region, t.expose());
                            }
                        } else {
                            for (name, _, _, wanted) in take_where(&mut self.token_wait, |w| w.1 == *title) {
                                self.token_ready(&name, wanted, token.as_ref().ok().cloned());
                            }
                        }
                    }
                    if matches!(e, social::Event::Online { .. }) {
                        self.diag_due = Some(Instant::now() + Duration::from_secs(25));
                        self.gifts_due = Some(Instant::now() + Duration::from_secs(2));
                        // A page opened before the sign-in was possible starts again, now signed in.
                        if self.web.is_some() && !self.web_has_ticket {
                            self.forget_web();
                            self.web_started = false;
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
                Msg::Exited(n, r) => {
                    let st = self.states.entry(n).or_default();
                    st.running = false;
                    st.stopping = false;
                    if let Err(e) = r {
                        self.error = Some(format!("could not start the game: {e}"));
                    }
                }
            }
        }
        if let (Some(buf), Some(win)) = (frame, self.win.upgrade()) {
            let web = win.global::<crate::Web>();
            web.set_frame(slint::Image::from_rgba8(buf));
            web.set_has_frame(true);
        }
        any
    }

    pub(crate) fn open_login(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let url = login::app_login_url(&game.region);
        let window = login::webview_helper().is_some();
        self.login = Some(LoginForm { name: name.into(), url: url.clone(), error: None, busy: false, window });
        if window {
            let send = self.sender();
            let name = name.to_string();
            std::thread::spawn(move || match login::web_login(&url) {
                Ok(token) => {
                    let r = login::finish_login(&game, &name, &token).map(|_| ()).map_err(|e| format!("{e:#}"));
                    send(Msg::LoginDone(name, r));
                }
                Err(e) => send(Msg::WindowFailed(format!("{e:#}"))),
            });
        } else {
            login::open_browser(&url);
        }
    }

    pub(crate) fn logout(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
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
        if let Some(game) = self.cfg.games.get(&name).cloned() {
            let send = self.sender();
            std::thread::spawn(move || {
                let r = login::finish_login(&game, &name, &paste).map(|_| ()).map_err(|e| format!("{e:#}"));
                send(Msg::LoginDone(name, r));
            });
        }
    }

    pub(crate) fn login_use_browser(&mut self) {
        if let Some(f) = &mut self.login {
            f.window = false;
            login::open_browser(&f.url);
        }
    }

    pub(crate) fn add_open(&mut self) {
        self.add = Some(AddForm { product: "wow".into(), region: "eu".into(), detected: find_installs(), ..Default::default() });
    }

    /// Adds the game described by the dialog; on failure the dialog stays and the error is shown.
    pub(crate) fn add_confirm(&mut self, f: AddForm) -> bool {
        let root = PathBuf::from(&f.root);
        match Install::open(&root).and_then(|i| i.row(&f.product).map(|_| ())) {
            Ok(()) => {
                let game = Game {
                    launcher_login: f.product.starts_with("wow"),
                    product: f.product,
                    root: root.canonicalize().unwrap_or(root),
                    region: f.region,
                    prefix: if f.prefix.is_empty() { None } else { Some(f.prefix.into()) },
                    runtime: None,
                    launcher: Launcher::Proton,
                    launch_key: None,
                    exe: None,
                    args: vec![],
                    env: Default::default(),
                    install: None,
                };
                self.cfg.games.insert(f.name.clone(), game);
                self.cfg.apply_settings();
                self.selected = Some(f.name.clone());
                self.save();
                self.check(&f.name);
                true
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                false
            }
        }
    }

    // ---------- installing ----------

    /// Asks the patch server and CDN about a product so the install dialog can offer its languages and options.
    pub(crate) fn fetch_install_info(&mut self, product: &str, region: &str) {
        let Some(f) = self.add.as_mut() else { return };
        f.product = product.to_string();
        f.region = region.to_string();
        f.info = None;
        f.info_busy = true;
        f.info_applied.set(false);
        let send = self.sender();
        let (product, region) = (product.to_string(), region.to_string());
        std::thread::spawn(move || {
            let r = (|| -> anyhow::Result<bnr_core::fresh::ProductInfo> {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                rt.block_on(async {
                    let remote = bnr_core::fresh::fetch_remote(&region, &product).await?;
                    bnr_core::fresh::product_info(&remote).await
                })
            })();
            send(Msg::InstallInfo(product, r.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Registers the game from the install dialog and starts downloading it.
    pub(crate) fn install_confirm(&mut self, req: InstallRequest) -> bool {
        let Some(info) = self.add.as_ref().and_then(|f| f.info.clone()).filter(|_| self.add.as_ref().is_some_and(|f| f.product == req.product)) else {
            self.error = Some("still reading the game's details, try again in a moment".into());
            return false;
        };
        let Some(entry) = bnr_core::catalog::find(&req.product) else { return false };
        if req.root.trim().is_empty() {
            self.error = Some("choose an install folder".into());
            return false;
        }
        let root = PathBuf::from(req.root.trim());
        let finished = Install::open(&root).ok().and_then(|i| i.info.product(&req.product).map(|r| !r.build_key.is_empty())) == Some(true);
        if finished {
            self.error = Some(format!("{} is already installed there; use \"Add existing install\"", entry.name));
            return false;
        }
        let prefix = if req.prefix.trim().is_empty() {
            self.cfg.settings_of(bnr_core::catalog::family_id(&req.product)).prefix.unwrap_or_else(|| {
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                home.join(".local/share/bnr/prefix")
            })
        } else {
            PathBuf::from(req.prefix.trim())
        };
        let _ = std::fs::create_dir_all(&prefix);
        let base = bnr_core::catalog::slug(entry.name);
        let mut name = base.clone();
        let mut n = 2;
        while self.cfg.games.contains_key(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        let choice = bnr_core::config::InstallChoice { locale: req.locale, skip: req.skip };
        let game = bnr_core::fresh::new_game(&req.product, &root, &req.region, Some(prefix), &info, choice);
        self.cfg.games.insert(name.clone(), game);
        self.selected = Some(name.clone());
        self.save();
        self.start_install(&name);
        true
    }

    /// Downloads a game that is not (fully) installed; an interrupted install resumes from what was committed.
    pub(crate) fn start_install(&mut self, name: &str) {
        let Some(game) = self.cfg.games.get(name).cloned() else { return };
        let choice = game.install.clone().unwrap_or(bnr_core::config::InstallChoice { locale: "enUS".into(), skip: vec![] });
        let st = self.states.entry(name.into()).or_default();
        st.check = Check::NotInstalled;
        let cancel = Arc::new(AtomicBool::new(false));
        st.updating = Some(cancel.clone());
        st.progress = None;
        st.samples.clear();
        let limiter = self.limiter.clone();
        let send = Arc::new(self.sender());
        let name = name.to_string();
        std::thread::spawn(move || {
            let r = guarded(|| {
                let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
                let opts = Options { dry_run: false, force: true, concurrency: 16, cancel, limiter };
                let (s, n) = (send.clone(), name.clone());
                let rep = move |e: Event| match e {
                    Event::Log(_) => {}
                    Event::Progress { done, total, bytes_done, bytes_total } => s(Msg::Progress(n.clone(), done, total, bytes_done, bytes_total)),
                };
                rt.block_on(bnr_core::fresh::install(&game, &choice.locale, &choice.skip, &opts, &rep))
            });
            send(Msg::UpdateDone(name, r.map_err(|e| format!("{e:#}"))));
        });
    }

    // ---------- chat ----------

    /// The game whose region chat uses: the selected one, else any.
    fn chat_game(&self) -> Option<Game> {
        self.selected.as_ref().and_then(|n| self.cfg.games.get(n)).or_else(|| self.cfg.games.values().next()).cloned()
    }

    pub(crate) fn chat_region(&self) -> Option<String> {
        self.chat_game().map(|g| g.region)
    }

    pub(crate) fn chat_logged_in(&self) -> bool {
        self.chat_region().is_some_and(|r| login::chat_login_saved(&r))
    }

    /// Connects to chat when a chat login is saved; credentials are prepared off the UI thread.
    pub(crate) fn start_social(&mut self) {
        if self.social.is_some() || self.social_busy {
            return;
        }
        let Some(game) = self.chat_game() else { return };
        if !login::chat_login_saved(&game.region) {
            return;
        }
        self.social_busy = true;
        self.chat.link = crate::chat::Link::Connecting;
        self.chat.dirty = true;
        let send = self.sender();
        std::thread::spawn(move || send(Msg::SocialCreds(login::chat_credentials(&game).map(|c| social::Credentials { renew: true, ..c }).map_err(|e| format!("{e:#}")))));
    }

    pub(crate) fn chat_send(&self, c: social::Command) {
        if let Some(s) = &self.social {
            s.send(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_survives_a_byte_count_past_the_total() {
        // The download reported more bytes than the manifest listed; this used to underflow when computing the time left.
        let (frac, text) = progress_line(297 << 20, 260 << 20, Some(5e6));
        assert_eq!(frac, 1.0);
        assert!(text.starts_with("100%") && text.contains("0s left"), "{text}");
        let (frac, text) = progress_line(0, 0, None);
        assert_eq!(frac, 0.0);
        assert!(text.contains("..."));
        let (frac, text) = progress_line(50, 200, Some(25.0));
        assert_eq!(frac, 0.25);
        assert!(text.contains("6s left"), "{text}");
    }
}
