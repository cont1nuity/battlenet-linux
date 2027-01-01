use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub games: BTreeMap<String, Game>,
    #[serde(default)]
    pub settings: Settings,
    /// How each game (all its versions together) is run, keyed by `catalog::family_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub game_settings: BTreeMap<String, GameSettings>,
    /// The games (by name) waiting to download, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<String>,
    /// Downloads that were started and not finished, by game name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub downloads: BTreeMap<String, Partial>,
    /// The games that were being deleted, or queued for it, when the config was saved. That does not go on after a restart:
    /// nobody was asked about what is in the folder by then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleting: Vec<String>,
}

/// Whether a version updates itself or only when asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    Keep,
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadKind {
    Install,
    Update,
    Repair,
    /// Nothing to download: what no installed version needs gets deleted.
    Clean,
    /// The game itself gets deleted, but not its player's own files with `keep`; with `prefix` its Wine prefix too.
    Delete {
        keep: bool,
        prefix: bool,
        /// The question said that everything in the folder goes: it was the last version there.
        last: bool,
    },
}

/// A download that was started and not finished, kept to resume it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partial {
    pub kind: DownloadKind,
    /// Paused by the user, so it stays put until resumed.
    #[serde(default)]
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build: String,
    /// Bytes to download, and bytes done.
    #[serde(default)]
    pub full: u64,
    #[serde(default)]
    pub done: u64,
    /// When it last started, in seconds since 1970.
    #[serde(default)]
    pub started: u64,
}

impl Partial {
    /// A deletion the user stopped. It is over: nothing may start it again but a new question.
    pub fn stopped_deletion(&self) -> bool {
        self.held && matches!(self.kind, DownloadKind::Delete { .. })
    }
}

/// Run settings shared by every version of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameSettings {
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default)]
    pub launcher: Launcher,
    /// Start WoW with the saved login (`-launcherlogin`); on unless turned off.
    #[serde(default = "yes")]
    pub launcher_login: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl Default for GameSettings {
    fn default() -> Self {
        Self { region: default_region(), prefix: None, runtime: None, launcher: Launcher::default(), launcher_login: true, args: vec![], env: BTreeMap::new() }
    }
}

impl GameSettings {
    pub fn of(g: &Game) -> Self {
        Self { region: g.region.clone(), prefix: g.prefix.clone(), runtime: g.runtime.clone(), launcher: g.launcher, launcher_login: g.launcher_login, args: g.args.clone(), env: g.env.clone() }
    }

    fn apply_to(&self, g: &mut Game) {
        g.region = self.region.clone();
        g.prefix = self.prefix.clone();
        g.runtime = self.runtime.clone();
        g.launcher = self.launcher;
        g.launcher_login = self.launcher_login;
        g.args = self.args.clone();
        g.env = self.env.clone();
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterLaunch {
    #[default]
    Keep,
    Minimize,
    Close,
}

/// What the window shows when the launcher starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StartPage {
    Installed = 1,
    Favorites = 2,
    Last = 3,
    /// Also a value this version does not know: the rest of the config still loads.
    #[default]
    #[serde(other)]
    Mine = 0,
}

/// Launcher-wide options, modelled on the official client's Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Where the account logs in (friends, chat and the shop go with it) and what a new game starts with. `Config::load`
    /// fills it in where a config has none yet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    /// The Wine prefix a new game starts with; without one each game gets its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<PathBuf>,
    #[serde(default)]
    pub limit_download: bool,
    #[serde(default = "default_limit")]
    pub download_limit_kbps: u32,
    #[serde(default)]
    pub limit_while_playing: bool,
    #[serde(default = "default_playing_limit")]
    pub playing_limit_kbps: u32,
    /// Update games as soon as a check finds a new build.
    #[serde(default)]
    pub auto_update: bool,
    /// How many downloads run together.
    #[serde(default = "default_downloads_at_once")]
    pub downloads_at_once: u32,
    /// Downloads wait while a game is running.
    #[serde(default)]
    pub pause_while_playing: bool,
    #[serde(default)]
    pub after_launch: AfterLaunch,
    /// Games (by name) shown in the tray menu.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorites: Vec<String>,
    /// A desktop notification for a new chat message, unless a game is running.
    #[serde(default = "yes")]
    pub notify_messages: bool,
    #[serde(default = "yes")]
    pub message_sound: bool,
    /// Closing the window leaves the launcher running in the tray.
    #[serde(default)]
    pub close_to_tray: bool,
    /// Parts of the window the user can switch off.
    #[serde(default = "yes")]
    pub show_shop: bool,
    #[serde(default = "yes")]
    pub show_news: bool,
    #[serde(default = "yes")]
    pub show_gifts: bool,
    #[serde(default = "yes")]
    pub show_friends: bool,
    /// What a game's page shows: its news (and the carousel on top of them) and the artwork behind the controls.
    #[serde(default = "yes")]
    pub page_news: bool,
    #[serde(default = "yes")]
    pub page_featured: bool,
    #[serde(default = "yes")]
    pub page_art: bool,
    /// The versions shown as tiles that wrap into rows, instead of side by side in one row.
    #[serde(default)]
    pub page_grid: bool,
    /// The version and account lists above Play can be left out.
    #[serde(default = "yes")]
    pub page_version_box: bool,
    #[serde(default = "yes")]
    pub page_account_box: bool,
    /// How wide a version's tile is, and how tall (0: as tall as the window).
    #[serde(default = "default_tile_width")]
    pub tile_width: u32,
    #[serde(default)]
    pub tile_height: u32,
    /// Other versions of the game shown next to the one on the page, by product.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub side_by_side: Vec<String>,
    /// The games the account does not have, as last seen, so the library is right before the service has answered.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub not_owned: BTreeSet<String>,
    /// The products nobody can play now, or this account cannot (an ended beta, say), as last seen.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unavailable: BTreeSet<String>,
    /// The order of the games in the library, once one was moved; a game that is not in here comes last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_order: Vec<String>,
    /// The game started last of each game family, for the button on its card.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_played: BTreeMap<String, String>,
    /// Fades and slides between states.
    #[serde(default = "yes")]
    pub animations: bool,
    /// Look for a new version of the launcher now and then, and say so when there is one.
    #[serde(default = "yes")]
    pub check_for_updates: bool,
    /// A window with the changes shows up the first time after an update.
    #[serde(default = "yes")]
    pub show_whats_new: bool,
    /// The version that ran last, to notice an update.
    #[serde(default)]
    pub last_seen_version: String,
    /// The window's size when it was last changed, in logical pixels (0: never), and whether it was maximized.
    #[serde(default)]
    pub window_width: u32,
    #[serde(default)]
    pub window_height: u32,
    #[serde(default)]
    pub window_maximized: bool,
    #[serde(default)]
    pub start_page: StartPage,
    /// The game whose page was open last, and which of its versions, when that one is not set up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_game: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_version: Option<String>,
    /// Text size in percent: the whole interface, and the chat messages on top of that.
    #[serde(default = "hundred")]
    pub interface_text_percent: u32,
    #[serde(default = "hundred")]
    pub chat_text_percent: u32,
}

fn hundred() -> u32 {
    100
}

fn default_tile_width() -> u32 {
    250
}

fn default_downloads_at_once() -> u32 {
    2
}

fn yes() -> bool {
    true
}

fn default_limit() -> u32 {
    4096
}

fn default_playing_limit() -> u32 {
    512
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            region: String::new(),
            prefix: None,
            limit_download: false,
            download_limit_kbps: default_limit(),
            limit_while_playing: false,
            playing_limit_kbps: default_playing_limit(),
            auto_update: false,
            downloads_at_once: default_downloads_at_once(),
            pause_while_playing: false,
            after_launch: AfterLaunch::Keep,
            favorites: vec![],
            notify_messages: true,
            message_sound: true,
            close_to_tray: false,
            show_shop: true,
            show_news: true,
            show_gifts: true,
            show_friends: true,
            page_news: true,
            page_featured: true,
            page_art: true,
            page_grid: false,
            page_version_box: true,
            page_account_box: true,
            tile_width: default_tile_width(),
            tile_height: 0,
            side_by_side: vec![],
            not_owned: BTreeSet::new(),
            unavailable: BTreeSet::new(),
            library_order: vec![],
            last_played: BTreeMap::new(),
            animations: true,
            check_for_updates: true,
            show_whats_new: true,
            last_seen_version: String::new(),
            window_width: 0,
            window_height: 0,
            window_maximized: false,
            start_page: StartPage::default(),
            last_game: None,
            last_version: None,
            interface_text_percent: 100,
            chat_text_percent: 100,
        }
    }
}

impl Settings {
    /// Bytes per second to throttle downloads to right now; 0 means unlimited.
    pub fn effective_limit(&self, playing: bool) -> u64 {
        let kb = |k: u32| u64::from(k.max(1)) * 1024;
        if playing && self.limit_while_playing {
            kb(self.playing_limit_kbps)
        } else if self.limit_download {
            kb(self.download_limit_kbps)
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Launcher {
    /// Run the runtime's `proton` script directly
    #[default]
    Proton,
    /// Go through umu-run (Steam Runtime container), as Faugus does
    Umu,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Game {
    pub product: String,
    pub root: PathBuf,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default)]
    pub launcher: Launcher,
    /// WoW only: launch with `-launcherlogin` so the game logs in with the token saved by `bnet-client login`.
    #[serde(default)]
    pub launcher_login: bool,
    /// Registry key under `Launch Options` that holds the login (default derived from the product, e.g. WoW).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_key: Option<String>,
    // Overrides the exe picked from the product's game dir.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// What the game was installed with, kept so an interrupted install can be resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<InstallChoice>,
    /// Empty in an older config until `Config::fill_update_modes` sets it from the global switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_mode: Option<UpdateMode>,
    /// The language of the text picked in the settings. Else the one set in the prefix stays, or it is the system's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The same for what is spoken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<String>,
    /// The `.build.info` tags picked in Modify Install, until an update has brought them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modify: Option<String>,
    /// The `.build.info` tags the game was last seen with: the official client drops the row of a WoW version waiting for an update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_tags: Option<String>,
}

impl Game {
    pub fn same_install(&self, other: &Game) -> bool {
        self.product == other.product && self.root == other.root
    }

    /// Whether the game starts with the saved Battle.net login: always, only WoW can turn it off.
    pub fn uses_launcher_login(&self) -> bool {
        self.launcher_login || !self.product.starts_with("wow")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallChoice {
    pub locale: String,
    /// The spoken language, if not that of the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<String>,
    /// Optional packages left out; `None` if nobody chose, which goes by what was installed or what the game ticks itself.
    #[serde(flatten, with = "skipped")]
    pub skip: Option<Vec<String>>,
    /// Saved by versions without `own`: the folder was empty when the install started, so all in it came from the install.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_folder: bool,
    /// The names of what the install made in the folder. Only that may be deleted when it is cancelled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<String>,
    /// The launcher made the Wine prefix for this install.
    #[serde(default)]
    pub own_prefix: bool,
    /// Ended by the user, with what it had downloaded kept. It looks like an old version if its program is there already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
}

/// Saves that nobody chose as `unasked`: older versions left `skip` out when everything was ticked.
mod skipped {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Saved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skip: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unasked: bool,
    }

    pub fn serialize<S: Serializer>(skip: &Option<Vec<String>>, s: S) -> Result<S::Ok, S::Error> {
        Saved { skip: skip.clone(), unasked: skip.is_none() }.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
        let saved = Saved::deserialize(d)?;
        Ok((!saved.unasked).then(|| saved.skip.unwrap_or_default()))
    }
}

fn default_region() -> String {
    "eu".into()
}

pub fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bnet-client").join("config.toml")
}

/// The program was called `bnr` before; moves its folders to the new name so settings, logins and caches carry over.
pub fn migrate_legacy_dirs() {
    for (var, rel) in [("XDG_CONFIG_HOME", ".config"), ("XDG_STATE_HOME", ".local/state"), ("XDG_CACHE_HOME", ".cache")] {
        let base = std::env::var_os(var).map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rel)));
        if let Some(base) = base {
            migrate_dir(&base);
        }
    }
}

fn migrate_dir(base: &Path) {
    let (old, new) = (base.join("bnr"), base.join("bnet-client"));
    if old.is_dir() && !new.exists() {
        let _ = std::fs::rename(old, new);
    }
}

/// A path as somebody typed it, where `~/` is the home folder.
pub fn typed_path(text: &str) -> PathBuf {
    match text.trim().strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest.trim_start_matches('/')),
        None => text.trim().into(),
    }
}

impl Config {
    /// Whether a download other than `name`'s is unfinished in the folder `root`. No installed version needs its data yet.
    pub fn unfinished_beside(&self, name: &str, root: &Path) -> impl Iterator<Item = &Game> {
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let root = real(root);
        self.downloads.keys().filter(move |n| *n != name).filter_map(|n| self.games.get(n)).filter(move |g| real(&g.root) == root)
    }

    /// Notes that an install of `game` from the command line has begun and made `new` in its folder. Interrupted, it is a
    /// paused one: its data is not left over from another version.
    pub fn begin_install(&mut self, name: &str, game: &Game, new: &[String]) {
        if !(self.downloads.contains_key(name) && self.games.get(name).is_some_and(|g| g.same_install(game))) {
            self.follow_prefix(&game.product, game.prefix.as_deref().unwrap_or(Path::new("")));
            self.games.insert(name.into(), game.clone());
            self.downloads.insert(name.into(), Partial { kind: DownloadKind::Install, held: true, error: None, build: String::new(), full: 0, done: 0, started: 0 });
        }
        if let Some(c) = self.games.get_mut(name).and_then(|g| g.install.as_mut()) {
            c.own.extend(new.iter().cloned());
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let mut cfg: Self = toml::from_str(&s).with_context(|| format!("parsing {}", path.display()))?;
                cfg.apply_settings();
                cfg.fill_update_modes();
                cfg.fill_region();
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut cfg = Self::default();
                cfg.fill_region();
                Ok(cfg)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Makes every game follow the settings of its game: a game without any yet starts them from its own values, and
    /// one without a Wine prefix takes that of another game.
    pub fn apply_settings(&mut self) {
        // A game that already has a prefix is the better seed for the rest of its game.
        let mut seeds: Vec<&Game> = self.games.values().collect();
        seeds.sort_by_key(|g| g.prefix.is_none());
        for g in seeds {
            self.game_settings.entry(crate::catalog::family_id(&g.product).to_string()).or_insert_with(|| GameSettings::of(g));
        }
        // Settings made before the family had a game (just a region, say) take the prefix of the first game added.
        for g in self.games.values() {
            if let (Some(p), Some(s)) = (&g.prefix, self.game_settings.get_mut(crate::catalog::family_id(&g.product))) {
                s.prefix.get_or_insert_with(|| p.clone());
            }
        }
        let shared = self.game_settings.values().find_map(|s| s.prefix.clone());
        for g in self.games.values() {
            if let Some(s) = self.game_settings.get_mut(crate::catalog::family_id(&g.product)) {
                s.prefix = s.prefix.take().or_else(|| shared.clone());
            }
        }
        for g in self.games.values_mut() {
            if let Some(s) = self.game_settings.get(crate::catalog::family_id(&g.product)) {
                s.apply_to(g);
            }
        }
    }

    /// Gives each version without an update mode the one the global switch says now, so it keeps it after the switch changes.
    pub fn fill_update_modes(&mut self) {
        let mode = if self.settings.auto_update { UpdateMode::Keep } else { UpdateMode::OnDemand };
        for g in self.games.values_mut() {
            g.update_mode.get_or_insert(mode);
        }
    }

    /// Gives a config without a region the one WoW has, which the shop went by before there was a setting, else the one
    /// most of the other games have, else the one of the time zone.
    pub fn fill_region(&mut self) {
        if self.settings.region.is_empty() {
            let all: Vec<&String> = self.game_settings.values().map(|s| &s.region).collect();
            let most = all.iter().max_by_key(|r| all.iter().filter(|o| o == r).count()).copied();
            self.settings.region = match self.game_settings.get("wow").map(|s| &s.region).or(most) {
                Some(r) => r.clone(),
                None => crate::catalog::region_of_zone(&iana_time_zone::get_timezone().unwrap_or_default()).into(),
            };
        }
    }

    pub fn update_mode(&self, name: &str) -> UpdateMode {
        self.games.get(name).and_then(|g| g.update_mode).unwrap_or(if self.settings.auto_update { UpdateMode::Keep } else { UpdateMode::OnDemand })
    }

    /// The settings of a game, or what a game added now would start with.
    pub fn settings_of(&self, family: &str) -> GameSettings {
        self.game_settings.get(family).cloned().unwrap_or_else(|| {
            let shared = self.game_settings.values().find(|s| s.prefix.is_some());
            GameSettings {
                region: self.settings.region.clone(),
                prefix: self.default_prefix(family),
                runtime: shared.and_then(|s| s.runtime.clone()),
                launcher: shared.map(|s| s.launcher).unwrap_or_default(),
                ..Default::default()
            }
        })
    }

    /// The Wine prefix the versions of a game share, when one is set up.
    pub fn version_prefix(&self, product: &str) -> Option<PathBuf> {
        let family = crate::catalog::family_id(product);
        self.games.values().filter(|g| crate::catalog::family_id(&g.product) == family).find_map(|g| g.prefix.clone())
    }

    /// The Wine prefix a new game starts with, unless it is to get its own (`new_prefix`).
    pub fn default_prefix(&self, product: &str) -> Option<PathBuf> {
        self.version_prefix(product).or_else(|| self.settings.prefix.clone()).or_else(|| self.kept_prefix(product))
    }

    /// Same for an install that is there already, which may sit in a prefix.
    pub fn start_prefix(&self, product: &str, root: &Path) -> Option<PathBuf> {
        self.version_prefix(product).or_else(|| crate::install::prefix_of(root)).or_else(|| self.default_prefix(product))
    }

    /// The Wine prefix a removed game had, unless another game has it now, else one made for it; its saves may be in there.
    pub fn kept_prefix(&self, product: &str) -> Option<PathBuf> {
        let family = crate::catalog::family_id(product);
        let made = made_prefixes();
        let others = |p: &PathBuf| self.games.values().any(|g| g.prefix.as_ref() == Some(p)) || made.iter().any(|(f, m)| m == p && f != family);
        let last = self.game_settings.get(family).and_then(|s| s.prefix.clone()).filter(|p| !others(p));
        let newest = made.iter().rfind(|(f, _)| f == family).map(|(_, p)| p.clone());
        // One that is not there was only typed so far; one made here is gone, with a cancelled install say.
        last.clone().filter(|p| p.is_dir()).or(newest).or(last.filter(|p| !p.starts_with(prefixes_dir())))
    }

    /// A Wine prefix of the game's own, which another version of it shares. Proton sets it up at the first start.
    pub fn new_prefix(&self, product: &str) -> PathBuf {
        self.version_prefix(product).unwrap_or_else(|| {
            let (dir, family) = (prefixes_dir(), crate::catalog::family_id(product));
            let used = |p: &PathBuf| p.exists() || self.games.values().any(|g| g.prefix.as_ref() == Some(p));
            let mut names = std::iter::once(family.to_string()).chain((2..).map(|n| format!("{family}-{n}")));
            names.find_map(|n| Some(dir.join(n)).filter(|p| !used(p))).expect("the names never end")
        })
    }

    /// Settings outlive a game that is removed: the prefix in them must not replace that of the game about to be added.
    pub fn follow_prefix(&mut self, product: &str, prefix: &Path) {
        let family = crate::catalog::family_id(product);
        if !self.games.values().any(|g| crate::catalog::family_id(&g.product) == family)
            && let Some(s) = self.game_settings.get_mut(family)
            && let Some(old) = s.prefix.replace(prefix.to_path_buf())
        {
            // Caches kept in the old prefix, say.
            for v in s.env.values_mut() {
                if let Ok(rest) = Path::new(v).strip_prefix(&old) {
                    *v = prefix.join(rest).to_string_lossy().trim_end_matches('/').to_string();
                }
            }
        }
    }

    pub fn set_settings(&mut self, family: &str, s: GameSettings) {
        // The prefix made for an install may go with it when it is cancelled, but not another one set since.
        if self.game_settings.get(family).is_some_and(|old| old.prefix != s.prefix) {
            for i in self.games.values_mut().filter(|g| crate::catalog::family_id(&g.product) == family).filter_map(|g| g.install.as_mut()) {
                i.own_prefix = false;
            }
            for (n, p) in &mut self.downloads {
                if let DownloadKind::Delete { prefix, .. } = &mut p.kind
                    && self.games.get(n).is_some_and(|g| crate::catalog::family_id(&g.product) == family)
                {
                    *prefix = false;
                }
            }
        }
        self.game_settings.insert(family.to_string(), s);
        self.apply_settings();
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = self.clone();
        // Older versions cannot read a config with these kinds either, and would start with an empty one.
        let ends: BTreeMap<_, _> = file.downloads.extract_if(.., |_, p| matches!(p.kind, DownloadKind::Clean | DownloadKind::Delete { .. })).collect();
        file.queue.retain(|n| !ends.contains_key(n));
        file.deleting.extend(ends.into_iter().filter(|(_, p)| p.kind != DownloadKind::Clean).map(|(n, _)| n));
        if Self::load(path).is_err() {
            Self::keep_unreadable(path)?;
        }
        // A link stays one, also while the drive it points to is not mounted: then this fails.
        let target = if path.is_symlink() { path.canonicalize()? } else { path.into() };
        crate::update::write_replace(&target, toml::to_string_pretty(&file)?.as_bytes())?;
        Ok(())
    }

    /// Copies settings that cannot be read to a free name beside them: they may still hold every game.
    pub fn keep_unreadable(path: &Path) -> Result<PathBuf> {
        let old = std::fs::read(path)?;
        let free = |p: &PathBuf| std::fs::read(p).map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |kept| kept == old);
        let kept = (1..).map(|n| path.with_extension(format!("unreadable-{n}.toml"))).find(free).context("no free name")?;
        if !kept.exists() {
            // On the disk before the defaults replace the original, for a power cut in between.
            let copied = std::fs::copy(path, &kept).and_then(|_| std::fs::File::open(&kept)?.sync_all());
            copied.inspect_err(|_| _ = std::fs::remove_file(&kept)).context("keeping the settings that cannot be read")?;
        }
        Ok(kept)
    }

    /// Picks `name`, or the only configured game when `name` is None.
    pub fn pick(&self, name: Option<&str>) -> Result<(&str, &Game)> {
        match name {
            Some(n) => self
                .games
                .get_key_value(n)
                .map(|(k, v)| (k.as_str(), v))
                .with_context(|| format!("no game named '{n}' (see `bnet-client list`)")),
            None if self.games.len() == 1 => {
                let (k, v) = self.games.iter().next().unwrap();
                Ok((k.as_str(), v))
            }
            None => anyhow::bail!("several games configured, name one (see `bnet-client list`)"),
        }
    }
}

/// Where games get Wine prefixes of their own.
fn prefixes_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/bnet-client/prefixes")
}

/// The Wine prefixes that were made for games ("w3", "w3-2"), each with the game; it may be removed by now.
pub fn made_prefixes() -> Vec<(String, PathBuf)> {
    let dirs = std::fs::read_dir(prefixes_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
    let mut out: Vec<_> = dirs
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            let family = name.rsplit_once('-').filter(|(_, n)| n.parse::<u32>().is_ok()).map_or(name, |(f, _)| f);
            Some((family.to_string(), p))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn a_game_page_starts_with_everything_shown_in_one_row_at_the_default_size() {
        // The same for a new config and for one saved before these settings existed.
        for s in [Settings::default(), toml::from_str::<Settings>("").unwrap()] {
            assert!(s.page_news && s.page_featured && s.page_art && s.page_version_box && s.page_account_box);
            assert!(!s.page_grid && s.side_by_side.is_empty() && s.check_for_updates);
            assert_eq!((s.tile_width, s.tile_height), (250, 0), "250 wide, as tall as the window");
        }
    }

    #[test]
    fn old_folder_moves_to_the_new_name_once() {
        let base = std::env::temp_dir().join(format!("bnet-client-migrate-{}", std::process::id()));
        std::fs::create_dir_all(base.join("bnr")).unwrap();
        std::fs::write(base.join("bnr/config.toml"), "x").unwrap();
        migrate_dir(&base);
        assert_eq!(std::fs::read_to_string(base.join("bnet-client/config.toml")).unwrap(), "x");
        assert!(!base.join("bnr").exists());
        // a folder that already exists is not touched
        std::fs::create_dir_all(base.join("bnr")).unwrap();
        migrate_dir(&base);
        assert!(base.join("bnr").exists() && base.join("bnet-client/config.toml").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    use super::*;

    #[test]
    fn update_modes_start_from_the_global_switch() {
        let old: Config = toml::from_str("[settings]\nauto_update = true\n[games.wow]\nproduct = \"wow\"\nroot = \"/g\"\nregion = \"eu\"\n").unwrap();
        assert_eq!(old.settings.downloads_at_once, 2);
        assert!(!old.settings.pause_while_playing);
        assert!(old.queue.is_empty() && old.downloads.is_empty());
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.toml");
        old.save(&p).unwrap();
        let mut back = Config::load(&p).unwrap();
        assert_eq!(back.games["wow"].update_mode, Some(UpdateMode::Keep), "filled once from the global switch");
        back.settings.auto_update = false;
        assert_eq!(back.update_mode("wow"), UpdateMode::Keep, "a game keeps its own after the switch changes");
    }

    #[test]
    fn queue_and_partial_downloads_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.toml");
        let mut c = Config { queue: vec!["wow".into(), "classic".into()], ..Default::default() };
        c.downloads.insert("wow".into(), Partial { kind: DownloadKind::Repair, held: true, error: Some("disk full".into()), build: "11.0.7".into(), full: 100, done: 98, started: 7 });
        let delete = Partial { kind: DownloadKind::Delete { keep: true, prefix: false, last: true }, held: false, error: None, ..c.downloads["wow"].clone() };
        c.save(&p).unwrap();
        let back = Config::load(&p).unwrap();
        assert_eq!((&back.queue, &back.downloads), (&c.queue, &c.downloads));
        // Deleting does not go on, stopped or not: the folder may hold something else by now. It is told, also when the
        // command line saved the config in between, but not for unused data.
        c.downloads.insert("classic".into(), delete.clone());
        c.downloads.insert("ptr".into(), Partial { kind: DownloadKind::Clean, ..delete });
        c.queue.push("ptr".into());
        for held in [false, true] {
            c.downloads.get_mut("classic").unwrap().held = held;
            c.save(&p).unwrap();
            Config::load(&p).unwrap().save(&p).unwrap();
            let back = Config::load(&p).unwrap();
            assert!(back.queue == ["wow"] && back.downloads.keys().eq(["wow"]) && back.deleting == ["classic"]);
        }
    }

    #[test]
    fn an_install_from_the_command_line_counts_as_unfinished_until_it_is_done() {
        let d = tempfile::tempdir().unwrap();
        let choice = InstallChoice { locale: "enUS".into(), speech: None, skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled: false };
        let new = Game { root: d.path().into(), install: Some(choice), ..game("wowt", Some("/p")) };
        let mut c = Config::default();
        c.begin_install("ptr", &new, &["_ptr_".into()]);
        assert_eq!((c.unfinished_beside("wow", d.path()).count(), c.downloads["ptr"].held), (1, true));
        // Run again, it goes on: what is its own is not forgotten.
        c.begin_install("ptr", &new, &[]);
        assert_eq!(c.games["ptr"].install.as_ref().unwrap().own, ["_ptr_"]);
    }

    #[test]
    fn effective_limit_follows_playing_state() {
        let mut s = Settings::default();
        assert_eq!(s.effective_limit(false), 0);
        s.limit_download = true;
        s.download_limit_kbps = 2000;
        assert_eq!(s.effective_limit(false), 2000 * 1024);
        assert_eq!(s.effective_limit(true), 2000 * 1024);
        s.limit_while_playing = true;
        s.playing_limit_kbps = 300;
        assert_eq!(s.effective_limit(true), 300 * 1024);
        assert_eq!(s.effective_limit(false), 2000 * 1024);
    }

    fn game(product: &str, prefix: Option<&str>) -> Game {
        Game { product: product.into(), root: "/g".into(), region: "eu".into(), prefix: prefix.map(Into::into), runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: BTreeMap::new(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None }
    }

    #[test]
    fn settings_are_shared_by_every_version_of_a_game() {
        let mut c = Config::default();
        c.games.insert("wow".into(), game("wow", Some("/p")));
        c.games.insert("classic".into(), game("wow_classic", None));
        c.games.insert("d4".into(), game("fenris", None));
        c.apply_settings();
        assert_eq!(c.games["classic"].prefix.as_deref(), Some(Path::new("/p")), "an older entry without settings follows the game");
        let mut s = c.settings_of("wow");
        s.runtime = Some("GE-Proton".into());
        s.region = "us".into();
        s.env.insert("DXVK_HUD".into(), "fps".into());
        c.set_settings("wow", s);
        for n in ["wow", "classic"] {
            assert_eq!((c.games[n].runtime.as_deref(), c.games[n].region.as_str(), c.games[n].env.len()), (Some("GE-Proton"), "us", 1), "{n}");
        }
        assert_eq!(c.games["d4"].region, "eu", "another game is not touched");
        assert!(c.games["d4"].env.is_empty());
        // What is stored follows the same rule after a reload.
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.toml");
        c.save(&p).unwrap();
        let back = Config::load(&p).unwrap();
        assert_eq!(back.games["classic"].runtime.as_deref(), Some("GE-Proton"));
        assert_eq!(back.settings_of("fenris").prefix.as_deref(), Some(Path::new("/p")), "a game not added yet starts with the shared prefix");
    }

    #[test]
    fn the_account_has_a_region_of_its_own() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.toml");
        std::fs::write(&p, "[games.d4]\nproduct = \"fenris\"\nroot = \"/g\"\nregion = \"us\"\n[games.wow]\nproduct = \"wow\"\nroot = \"/w\"\nregion = \"kr\"\n").unwrap();
        let mut c = Config::load(&p).unwrap();
        assert_eq!(c.settings.region, "kr", "an older config keeps the region WoW has");
        assert_eq!(c.settings_of("pro").region, "kr", "a game not added yet starts with it");
        assert_eq!(c.games["d4"].region, "us", "a game keeps its own");
        let mut s = c.settings_of("wow");
        s.region = "eu".into();
        c.set_settings("wow", s);
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap().settings.region, "kr", "it no longer follows a game");
        std::fs::write(&p, "[games.d4]\nproduct = \"fenris\"\nroot = \"/g\"\nregion = \"tw\"\n").unwrap();
        assert_eq!(Config::load(&p).unwrap().settings.region, "tw", "without WoW, the one of the other games");
        assert!(!Config::load(&d.path().join("missing.toml")).unwrap().settings.region.is_empty());
    }

    #[test]
    fn a_typed_path_can_start_at_the_home_folder() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(typed_path(" ~/Games/a b "), home.join("Games/a b"));
        assert_eq!((typed_path("/x/~/y"), typed_path("")), ("/x/~/y".into(), "".into()));
    }

    #[test]
    fn a_new_game_starts_with_the_prefix_for_new_games() {
        let mut c = Config::default();
        c.games.insert("wow".into(), game("wow", Some("/wow")));
        // Not a real game: one of those may have a prefix on this computer.
        assert_eq!(c.default_prefix("none"), None);
        assert_eq!(c.settings_of("none").prefix, None, "not that of another game");
        c.settings.prefix = Some("/all".into());
        assert_eq!(c.default_prefix("none").as_deref(), Some(Path::new("/all")));
        assert_eq!((c.default_prefix("wow_classic"), c.new_prefix("wow_classic")), (Some("/wow".into()), "/wow".into()), "versions share one");

        // The prefix a game had stays its own, unless another game took it.
        let had = tempfile::tempdir().unwrap();
        c.settings.prefix = None;
        c.game_settings.insert("none".into(), GameSettings { prefix: Some(had.path().into()), ..Default::default() });
        c.apply_settings();
        assert_eq!(c.default_prefix("none").as_deref(), Some(had.path()));
        c.games.insert("pro".into(), game("pro", had.path().to_str()));
        assert_eq!(c.default_prefix("none"), None);

        // One set before the game is installed need not be there yet.
        c.game_settings.get_mut("none").unwrap().prefix = Some("/typed".into());
        assert_eq!(c.default_prefix("none").as_deref(), Some(Path::new("/typed")));
        // One made for it and deleted since is not offered again.
        c.game_settings.get_mut("none").unwrap().prefix = Some(prefixes_dir().join("none-7"));
        assert_eq!(c.default_prefix("none"), None);

        // Around the folder comes before both, another version of the game before that.
        let root = had.path().join("drive_c/Games");
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(c.start_prefix("none", &root).as_deref(), Some(had.path()));
        assert_eq!(c.start_prefix("wow_classic", &root).as_deref(), Some(Path::new("/wow")));
    }

    #[test]
    fn an_install_an_older_version_saved_with_everything_ticked_goes_on_that_way() {
        let old: InstallChoice = toml::from_str("locale = \"enUS\"").unwrap();
        assert_eq!(old.skip, Some(vec![]));
        let own = vec!["Data".into()];
        for c in [InstallChoice { skip: Some(vec!["hd".into()]), ..old.clone() }, InstallChoice { skip: None, own, ..old.clone() }, old] {
            assert_eq!(toml::from_str::<InstallChoice>(&toml::to_string(&c).unwrap()).unwrap(), c);
        }
    }

    #[test]
    fn a_prefix_set_during_an_install_is_not_the_one_made_for_it() {
        let mut c = Config::default();
        let choice = InstallChoice { locale: "enUS".into(), speech: None, skip: Some(vec![]), own_folder: false, own: vec![], own_prefix: true, cancelled: false };
        c.games.insert("w3".into(), Game { install: Some(choice), ..game("w3", Some("/made")) });
        c.apply_settings();
        // Nor the one a deletion that waits may take along.
        let delete = Partial { kind: DownloadKind::Delete { keep: true, prefix: true, last: true }, held: false, error: None, build: String::new(), full: 0, done: 0, started: 0 };
        c.downloads.insert("w3".into(), delete);
        let own = |c: &Config| {
            let own = c.games["w3"].install.as_ref().unwrap().own_prefix;
            assert_eq!(c.downloads["w3"].kind, DownloadKind::Delete { keep: true, prefix: own, last: true });
            own
        };
        c.set_settings("w3", c.settings_of("w3"));
        assert!(own(&c));
        c.set_settings("w3", GameSettings { prefix: Some("/saves".into()), ..c.settings_of("w3") });
        assert!(!own(&c));
    }

    #[test]
    fn a_game_added_after_the_settings_keeps_its_prefix() {
        // An older launcher stored a region for WoW at a login without a game; the first game added must not lose its prefix to it.
        let mut c = Config::default();
        let mut s = c.settings_of("wow");
        s.region = "us".into();
        c.set_settings("wow", s);
        c.games.insert("wow".into(), game("wow", Some("/own")));
        c.apply_settings();
        assert_eq!(c.games["wow"].prefix.as_deref(), Some(Path::new("/own")));
        assert_eq!(c.games["wow"].region, "us", "the region chosen before stays");
        assert_eq!(c.settings_of("wow").prefix.as_deref(), Some(Path::new("/own")));
    }

    #[test]
    fn interface_parts_show_unless_switched_off() {
        let old: Config = toml::from_str("[settings]\nauto_update = true\n").unwrap();
        assert!(old.settings.animations, "animations are on unless switched off");
        assert!(old.settings.show_shop && old.settings.show_news && old.settings.show_gifts && old.settings.show_friends, "a config from before the option shows everything");
        let off: Config = toml::from_str("[settings]\nshow_news = false\n").unwrap();
        assert!(off.settings.show_shop && !off.settings.show_news);
        assert_eq!((old.settings.interface_text_percent, old.settings.chat_text_percent), (100, 100), "text sizes default to the current look");
    }

    #[test]
    fn a_start_page_of_a_later_version_does_not_cost_the_config() {
        for (text, page) in [("recent", StartPage::Mine), ("last", StartPage::Last)] {
            let c: Config = toml::from_str(&format!("[settings]\nregion = \"kr\"\nstart_page = \"{text}\"\n")).unwrap();
            assert_eq!((c.settings.region.as_str(), c.settings.start_page), ("kr", page));
        }
        assert!(toml::to_string(&Config::default()).unwrap().contains("start_page = \"mine\""));
    }

    #[test]
    fn saving_never_loses_the_old_settings() {
        use std::{io::Read, os::unix::fs::PermissionsExt};
        let d = tempfile::tempdir().unwrap();
        let (file, link) = (d.path().join("dotfiles.toml"), d.path().join("config.toml"));
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(Config::default().save(&link).is_err() && link.is_symlink(), "its drive is not mounted yet");
        for (n, broken) in [(1, "region = [first"), (2, "region = [second")] {
            std::fs::write(&file, broken).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let mut old = std::fs::File::open(&file).unwrap();
            Config::default().save(&link).unwrap();
            assert_eq!(std::fs::read_to_string(d.path().join(format!("config.unreadable-{n}.toml"))).unwrap(), broken);
            assert!(Config::load(&file).is_ok() && link.is_symlink());
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            // The old file was not written into, so a crash halfway leaves it whole.
            let mut text = String::new();
            old.read_to_string(&mut text).unwrap();
            assert_eq!(text, broken);
        }
        assert_eq!(d.path().read_dir().unwrap().count(), 4, "one copy of each, and nothing else is left behind");
    }

    #[test]
    fn roundtrip_and_pick() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c/config.toml");
        let mut c = Config::default();
        c.games.insert(
            "wow".into(),
            Game {
                product: "wow".into(),
                root: "/g/wow".into(),
                region: "eu".into(),
                prefix: Some("/p".into()),
                runtime: None,
                exe: None,
                launcher: Launcher::Proton,
                launcher_login: false,
                launch_key: None,
                install: None,
                update_mode: None,
                locale: None,
                speech: None,
                modify: None,
                installed_tags: None,
                args: vec![],
                env: BTreeMap::new(),
            },
        );
        c.save(&p).unwrap();
        let back = Config::load(&p).unwrap();
        assert_eq!(back.pick(None).unwrap().0, "wow");
        assert_eq!(back.games["wow"].prefix.as_deref(), Some(Path::new("/p")));
        assert!(back.pick(Some("nope")).is_err());
        assert!(Config::load(&d.path().join("missing.toml")).unwrap().games.is_empty());
    }
}
