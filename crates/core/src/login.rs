//! Battle.net web login without the official client.
//!
//! The login is Blizzard's own web page (2FA included). It ends in a redirect to
//! `http://localhost:0/?ST=<token>`; the token goes into the Wine registry under
//! `Launch Options\<key>` (DPAPI-protected `WEB_TOKEN`, as the official client does),
//! and the game reads it when started with the official client's arguments (`launch::command`).
use crate::config::Game;
use crate::install::Install;
use crate::launch;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Windows-side helper (DPAPI + registry); empty when the build had no mingw.
const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bnet-token.exe"));

/// Non-secret record of the last login, for display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    pub saved_at: u64,
    pub account_id: String,
    pub region: String,
    /// From the game service, once looked up.
    #[serde(default)]
    pub battletag: Option<String>,
    /// Every WoW license of the account in this region, banned or not, as the game service lists them.
    #[serde(default)]
    pub licenses: Vec<crate::bgs::License>,
    /// A license was written for a game, so a game without a pick of its own must not start with it.
    #[serde(default)]
    pub applied: bool,
    /// The game family the licenses belong to (the `Launch Options` key).
    #[serde(default)]
    pub key: String,
}

/// One helper at a time: concurrent Proton runs on one prefix fight over it and over their output.
static HELPER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Keeps the helper from running until it is dropped, for example while a prefix is deleted.
pub fn helper_turn() -> std::sync::MutexGuard<'static, ()> {
    HELPER_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bnet-client")
}

/// The state directory, owner-only: the helper may leave a token here for a moment.
pub(crate) fn private_state_dir() -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = state_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Replaces a file in the state directory whole, readable by the owner only.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    private_state_dir()?;
    let tmp = path.with_extension("tmp");
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?.write_all(data)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn saved_path(name: &str) -> PathBuf {
    state_dir().join(format!("login-{name}.json"))
}

fn saved(name: &str) -> Option<Saved> {
    serde_json::from_slice(&std::fs::read(saved_path(name)).ok()?).ok()
}

fn all_saved() -> Vec<Saved> {
    let Ok(dir) = std::fs::read_dir(state_dir()) else { return vec![] };
    dir.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("login-") && n.ends_with(".json")))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect()
}

/// Who is logged in for this game. One app login covers every game, so a game that was never looked up on its own
/// still has the account; what is known about it comes from the other games of the same account.
pub fn account_login(game: &Game, name: &str) -> Option<Saved> {
    if let Some(s) = saved(name) {
        return Some(s);
    }
    let token = parse_token(&std::fs::read_to_string(app_login(&game.region)?).ok()?).ok()?;
    let account_id = token.rsplit('-').next()?.to_string();
    let key = launch_key(game).unwrap_or_default();
    let same: Vec<Saved> = all_saved().into_iter().filter(|s| s.account_id == account_id && s.region.eq_ignore_ascii_case(&game.region)).collect();
    Some(Saved {
        saved_at: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        account_id,
        region: game.region.to_uppercase(),
        battletag: same.iter().find_map(|s| s.battletag.clone()),
        licenses: same.iter().find(|s| !key.is_empty() && s.key == key).map(|s| s.licenses.clone()).unwrap_or_default(),
        applied: false,
        key,
    })
}

/// The `Launch Options` key the game reads. Those of WoW, Diablo IV and StarCraft II are confirmed against a real install.
pub fn launch_key(game: &Game) -> Result<String> {
    if let Some(k) = &game.launch_key {
        return Ok(k.clone());
    }
    match game.product.as_str() {
        // Every WoW flavor is one game family to the service, with the same licenses and the same login.
        p if p.starts_with("wow") => Ok("WoW".into()),
        p => crate::catalog::find(p).map(|e| e.program.into()).with_context(|| format!("no known login key for product '{p}', set launch_key in the config")),
    }
}

pub fn login_url(region: &str, key: &str) -> String {
    let host = if region.eq_ignore_ascii_case("cn") { "account.battlenet.com.cn".to_string() } else { format!("{}.battle.net", region.to_lowercase()) };
    format!("https://{host}/login/en/?externalChallenge=login&app={key}")
}

/// Accepts the final redirect URL or the bare token and returns the `ST` token.
pub fn parse_token(input: &str) -> Result<String> {
    let input = input.trim();
    let raw = match input.find("ST=") {
        Some(i) if input.contains('?') || input.contains('&') => input[i + 3..].split(['&', '#']).next().unwrap_or(""),
        _ => input,
    };
    let parts: Vec<&str> = raw.split('-').collect();
    let ok = parts.len() == 3
        && parts[0].len() == 2
        && parts[0].chars().all(|c| c.is_ascii_alphabetic())
        && parts[1].len() == 32
        && parts[1].chars().all(|c| c.is_ascii_hexdigit())
        && !parts[2].is_empty()
        && parts[2].chars().all(|c| c.is_ascii_digit());
    if !ok {
        bail!("that is not a Battle.net login token (expected the address http://localhost:0/?ST=XX-<32 hex>-<digits>)");
    }
    Ok(raw.to_string())
}

/// The languages of the text and the speech the game starts in: the ones picked for it if installed, else the system's.
pub fn locales_of(game: &Game) -> (String, String) {
    locales_with(game, &installed_tags(game))
}

fn installed_tags(game: &Game) -> String {
    Install::open(&game.root).ok().and_then(|i| i.row(&game.product).ok().map(|r| r.tags.clone())).unwrap_or_default()
}

/// The text and speech languages that stay when the prefix has one set already, by the official client or the game: the
/// installed ones, or any ("any") when those are not known. None ("-") when one was picked here.
fn locales_to_keep(game: &Game, tags: &str) -> (String, String) {
    let of = |picked: &Option<String>, kind| {
        let installed = crate::modify::locales_in(tags, kind);
        match picked {
            Some(l) if installed.contains(l) => "-".into(),
            _ if installed.is_empty() => "any".into(),
            _ => installed.join(","),
        }
    };
    (of(&game.locale, "text"), of(&game.speech, "speech"))
}

/// The same if `tags` were installed.
pub fn locales_with(game: &Game, tags: &str) -> (String, String) {
    let of = |picked: &Option<String>, kind| {
        let installed = crate::modify::locales_in(tags, kind);
        picked.clone().filter(|l| installed.contains(l)).unwrap_or_else(|| crate::fresh::default_locale(&installed))
    };
    (of(&game.locale, "text"), of(&game.speech, "speech"))
}

/// Where the log files go, apart from the saved logins and tokens: this folder is safe to share when reporting a problem.
pub fn logs_dir() -> PathBuf {
    let dir = state_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Earlier versions kept the logs next to the saved logins; moves them to `logs_dir`.
pub fn migrate_logs() {
    let Ok(entries) = std::fs::read_dir(state_dir()) else { return };
    for p in entries.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "log")) {
        if let Some(name) = p.file_name() {
            let to = logs_dir().join(name);
            if !to.exists() {
                let _ = std::fs::rename(&p, to);
            }
        }
    }
}

/// The last lines Proton printed, for an error message ("" when there is nothing); the whole log stays in `helper.log`.
fn helper_log_tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(6)..];
    if tail.is_empty() {
        return String::new();
    }
    let mut s = format!(": {}", tail.join(" | "));
    if s.len() > 600 {
        s.truncate(s.floor_char_boundary(600));
        s.push_str("...");
    }
    format!("{s} (full output: {})", log.display())
}

/// Runs the helper inside the game's prefix and returns what it reported.
pub(crate) fn run_helper(game: &Game, args: &[&str], token: Option<&str>) -> Result<String> {
    if HELPER.is_empty() {
        bail!("this build has no token helper (x86_64-w64-mingw32-gcc was missing when it was compiled)");
    }
    let _turn = helper_turn();
    // Starting Proton makes a missing prefix: not for a game that was deleted with it while a lookup was under way.
    if game.prefix.as_ref().is_some_and(|p| !p.is_dir()) && !launch::installed(game) {
        bail!("the game is not installed");
    }
    let dir = private_state_dir()?;
    let exe = dir.join("bnet-token.exe");
    if std::fs::read(&exe).map(|b| b != HELPER).unwrap_or(true) {
        std::fs::write(&exe, HELPER)?;
    }
    let out = new_answer_file(&dir);
    let mut cmd = launch::build(game, exe.clone(), Some(dir.clone()), args.iter().map(|s| s.to_string()).collect())?;
    // Proton drops the console; the helper writes its result here instead.
    cmd.env("BNET_CLIENT_OUT", format!("Z:{}", out.display().to_string().replace('/', "\\")));
    if let Some(t) = token {
        cmd.env("BNET_CLIENT_TOKEN", t);
    }
    if let Some(id) = crate::device::identity() {
        cmd.env("BNET_CLIENT_IDENTITY", id);
    }
    // What Proton says goes to a file: when it fails, that is the only place that tells why.
    let log = logs_dir().join("helper.log");
    // The Proton of an earlier call can still be writing to the old one.
    let _ = std::fs::remove_file(&log);
    match std::fs::File::create(&log).and_then(|f| f.try_clone().map(|c| (f, c))) {
        Ok((f, f2)) => cmd.stdout(f).stderr(f2),
        Err(_) => cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()),
    };
    let child = cmd.spawn().context("starting the token helper through Proton")?;
    helper_answer(child, &out, &log, Duration::from_secs(90))
}

/// A file of its own for each answer: a helper given up on can still write later, and its answer, which may be a login
/// token, must not count for the next call. Such files are deleted here, also those of a launcher that has ended.
fn new_answer_file(dir: &Path) -> PathBuf {
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let me = std::process::id().to_string();
    for old in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = old.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("helper-out-").and_then(|n| n.split(['-', '.']).next()) else { continue };
        if pid == me || !Path::new("/proc").join(pid).exists() {
            let _ = std::fs::remove_file(old.path());
        }
    }
    dir.join(format!("helper-out-{me}-{}.txt", CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
}

/// What the helper writes to `out`. Proton itself stays until every program in the prefix has ended, a running game
/// included, so it is not waited for.
fn helper_answer(mut child: std::process::Child, out: &Path, log: &Path, limit: Duration) -> Result<String> {
    let mut deadline = std::time::Instant::now() + limit;
    let mut ended = false;
    loop {
        // Every answer ends with a line break, so a part of one does not count.
        if let Some(s) = std::fs::read_to_string(out).ok().filter(|s| s.ends_with('\n')) {
            let _ = std::fs::remove_file(out);
            // With nothing else running it ends by itself now, before the game starts in the same prefix.
            let grace = std::time::Instant::now() + Duration::from_secs(3);
            while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < grace {
                std::thread::sleep(Duration::from_millis(100));
            }
            // Nobody else would clear it away once it ends.
            std::thread::spawn(move || child.wait());
            return Ok(s.trim().to_string());
        }
        if !ended && let Some(st) = child.try_wait()? {
            if !st.success() {
                bail!("token helper failed ({st}){}", helper_log_tail(log));
            }
            // The helper's file may land a moment after the process exits.
            (ended, deadline) = (true, std::time::Instant::now() + Duration::from_secs(5));
        }
        if std::time::Instant::now() > deadline {
            if ended {
                bail!("token helper reported nothing");
            }
            let _ = child.kill();
            let _ = child.wait();
            bail!("token helper timed out{}", helper_log_tail(log));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Stores the token for the game, which logs in with it at its next start.
fn store_game_token(game: &Game, name: &str, token: &str) -> Result<Saved> {
    let key = launch_key(game)?;
    let region = game.region.to_uppercase();
    let tags = installed_tags(game);
    let ((text, speech), (keep_text, keep_speech)) = (locales_with(game, &tags), locales_to_keep(game, &tags));
    let r = run_helper(game, &["write", &key, &launch_region(game), &text, &speech, &keep_text, &keep_speech], Some(token))?;
    if r != "ok" {
        bail!("token helper could not store the login");
    }
    let account_id = token.rsplit('-').next().unwrap_or("").to_string();
    // A fresh token for the same account keeps what was looked up before.
    let same = account_login(game, name).filter(|o| o.account_id == account_id);
    let s = Saved {
        saved_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        account_id,
        region,
        battletag: same.as_ref().and_then(|o| o.battletag.clone()),
        licenses: same.as_ref().map(|o| o.licenses.clone()).unwrap_or_default(),
        applied: same.as_ref().is_some_and(|o| o.applied),
        key,
    };
    write_saved(name, &s)?;
    Ok(s)
}

fn write_saved(name: &str, s: &Saved) -> Result<()> {
    private_state_dir()?;
    std::fs::write(saved_path(name), serde_json::to_vec(s)?)?;
    Ok(())
}

/// The saved login's token, read back from the prefix. Secret: never log it.
pub(crate) fn export_token(game: &Game) -> Result<String> {
    let r = run_helper(game, &["export", &launch_key(game)?], None)?;
    match r.as_str() {
        "none" => bail!("no login saved in this prefix, log in first"),
        "undecryptable" => bail!("the saved login cannot be read, log in again"),
        _ => parse_token(&r).context("the saved login cannot be read"),
    }
}

/// The one login covers chat and the game: it is a login as the Battle.net app, like the official client's.
/// Its token lives here; the game's own token is made from it (see `finish_login`).
fn chat_token_path(region: &str) -> PathBuf {
    state_dir().join(format!("chat-{}.token", region.to_lowercase()))
}

/// Whether one login works in both regions: it does in all of them, only China has accounts of its own.
pub fn same_accounts(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case("cn") == b.eq_ignore_ascii_case("cn")
}

/// The saved app logins that are good for `region`, the newest first, whichever region they were saved for.
fn app_logins_in(dir: &Path, region: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut saved: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().and_then(|n| n.strip_prefix("chat-")?.strip_suffix(".token")).is_some_and(|r| same_accounts(r, region)))
        .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path()))
        .collect();
    saved.sort();
    saved.into_iter().rev().map(|(_, p)| p).collect()
}

fn app_login(region: &str) -> Option<PathBuf> {
    app_logins_in(&state_dir(), region).into_iter().next()
}

pub fn chat_login_saved(region: &str) -> bool {
    app_login(region).is_some()
}

/// Replaces the saved app login with the one a sign-in handed out for the next start; a failure is only logged.
pub fn save_chat_token(region: &str, token: &str) {
    if let Err(e) = parse_token(token).and_then(|t| write_chat_token(region, &t)) {
        note_chat(&format!("the login for the next start was not saved: {e:#}"));
    }
}

fn write_chat_token(region: &str, token: &str) -> Result<()> {
    let path = chat_token_path(region);
    write_private(&path, token.as_bytes())?;
    // The ones it replaces, which would run out unused.
    for old in app_logins_in(&state_dir(), region).into_iter().filter(|p| *p != path) {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// The name the user logged in with (an email address, usually), out of the address the login ends in. The official
/// client keeps it too and sends it along with the token.
fn account_name(address: &str) -> Option<String> {
    let query = address.trim().split_once('?')?.1;
    let raw = query.split(['&', '#']).find_map(|p| p.strip_prefix("accountName="))?;
    let name = percent_encoding::percent_decode_str(raw).decode_utf8().ok()?.to_lowercase();
    (!name.is_empty() && name.len() <= 320 && !name.chars().any(|c| c.is_control() || c.is_whitespace())).then_some(name)
}

fn account_name_path() -> PathBuf {
    state_dir().join("account-name")
}

/// Keeps the account name with the number of the account it belongs to, so it never goes with another one's token.
fn save_account_name(address: &str) {
    if let (Some(name), Ok(token)) = (account_name(address), parse_token(address)) {
        let _ = write_private(&account_name_path(), format!("{} {name}", account_of(&token)).as_bytes());
    }
}

fn saved_account_name(token: &str) -> Option<String> {
    name_for(&std::fs::read_to_string(account_name_path()).ok()?, token)
}

fn name_for(saved: &str, token: &str) -> Option<String> {
    saved.split_once(' ').filter(|(account, _)| *account == account_of(token)).map(|(_, name)| name.to_string())
}

/// The account number a login token ends with.
fn account_of(token: &str) -> &str {
    token.rsplit('-').next().unwrap_or_default()
}

/// The address of the login page to use for the single login.
pub fn app_login_url(region: &str) -> String {
    // The page the official client opens, which keeps the web session for later security checks.
    if region.eq_ignore_ascii_case("cn") { login_url(region, "App") } else { "https://account.battle.net/login/en/login.app?app=app".to_string() }
}

/// Shows the login page in the login window and finishes the login with the token it returns.
pub fn login_all(game: &Game, name: &str) -> Result<Saved> {
    let token = web_login(&app_login_url(&game.region))?;
    finish_login(game, name, &token)
}

/// Takes the token (or the address it ends up in), keeps it for chat, and asks the service for the game's token.
pub fn finish_login(game: &Game, name: &str, input: &str) -> Result<Saved> {
    let token = parse_token(input)?;
    save_account_name(input);
    write_chat_token(&game.region, &token)?;
    let game_token = mint_game_token(game).inspect_err(|_| chat_logout(&game.region))?;
    if game_token.rsplit('-').next() != token.rsplit('-').next() {
        chat_logout(&game.region);
        bail!("the service made a login for a different account");
    }
    // The user asked for this login, so it may come before the game is there.
    if let Some(p) = &game.prefix {
        std::fs::create_dir_all(p)?;
    }
    in_turn(game, || store_game_token(game, name, &game_token))
}

/// Storing a login sets the region too, so it waits until a starting version of the game has read its own.
fn in_turn<T>(game: &Game, store: impl FnOnce() -> T) -> T {
    let turn = crate::launch::start_turn(game);
    let _held = turn.lock().unwrap_or_else(|e| e.into_inner());
    store()
}

/// The region a login token belongs to: its prefix ("EU-...").
fn region_of(token: &str) -> String {
    token.split('-').next().unwrap_or("eu").to_lowercase()
}

/// Takes the token (or the address it ends up in) and keeps it as the app login, with no game involved: chat, the
/// friends list and the shop need nothing else. A game's own login is made from it when the game starts.
pub fn finish_app_login(input: &str) -> Result<()> {
    let token = parse_token(input)?;
    save_account_name(input);
    write_chat_token(&region_of(&token), &token)
}

/// Forgets the app login and everything kept with it (the games' saved logins and the web session), with no game needed.
pub fn clear_app_login() {
    clear_app_login_in(&state_dir());
}

fn clear_app_login_in(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "account-name" || (name.starts_with("chat-") && name.ends_with(".token")) || (name.starts_with("login-") && name.ends_with(".json")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir.join("webview"));
}

fn chat_logout(region: &str) {
    chat_logout_in(&state_dir(), region);
}

/// The login may be saved under the account's region instead of the game's, so every one good for `region` goes.
fn chat_logout_in(dir: &Path, region: &str) {
    for p in app_logins_in(dir, region) {
        let _ = std::fs::remove_file(p);
    }
}

/// Makes a fresh game login from the app login and stores it, as the official client does just before it starts a game.
pub fn refresh_game_login(game: &Game, name: &str) -> Result<()> {
    let token = mint_game_token(game)?;
    store_game_token(game, name, &token).map(|_| ())
}

/// Stores a game login token the service just made (see `social::Command::GameToken`).
pub fn store_minted_game_login(game: &Game, name: &str, token: &str) -> Result<()> {
    store_game_token(game, name, &parse_token(token)?).map(|_| ())
}

/// The region the game signs in at, as it reads it: a development build's is that of the test servers.
fn launch_region(game: &Game) -> String {
    if !crate::catalog::is_test_realm(&game.product) {
        game.region.to_uppercase()
    } else if game.region.eq_ignore_ascii_case("cn") {
        "CXX".into()
    } else {
        "XX".into()
    }
}

/// All versions of the game read one region and one game account, but each needs its own (a PTR signs in on the test
/// servers, Classic may play with another license than Retail): they are set before each start. A development build
/// asks for its game account in the game. `account`: the one the launcher shows, if any. `region_set`: a login stored
/// just now set the region already.
pub fn keep_versions_apart(game: &Game, name: &str, account: Option<&str>, region_set: bool) -> Result<()> {
    let product = game.product.as_str();
    let mut s = account_login(game, name);
    if crate::catalog::is_test_realm(product) {
        return ask_in_game(game, s.as_ref());
    }
    let wanted = s.as_ref().and_then(|s| {
        account.map(String::from).or_else(|| s.choice(product)).or_else(|| {
            if !s.applied && s.before_test().is_none() {
                return None;
            }
            // One that was set for another version must not carry over to this one.
            let current = game_account(game).ok().flatten();
            s.license_for(product, current.as_deref()).or_else(|| s.licenses.first().filter(|_| s.applied).map(|l| l.name.clone()))
        })
    });
    let wanted = wanted.filter(|w| valid_game_account(w));
    let region = launch_region(game);
    let values: Vec<(&str, &str)> = [("REGION", region.as_str())].into_iter().filter(|_| !region_set).chain(wanted.as_deref().map(|w| ("GAME_ACCOUNT", w))).collect();
    if !values.is_empty() {
        set_values(game, &values)?;
    }
    if let (Some(_), Some(s)) = (&wanted, s.as_mut().filter(|s| !s.applied)) {
        s.applied = true;
        let _ = write_saved(name, s);
    }
    if account.is_some() && wanted.is_none() {
        bail!("the game account has a name that cannot be set");
    }
    Ok(())
}

/// Sets a development build's region and takes out the game account: with one there the game would not ask. A live one is
/// remembered for the live versions nobody picked a license for.
fn ask_in_game(game: &Game, login: Option<&Saved>) -> Result<()> {
    let account = run_helper(game, &["ask", &launch_key(game)?, &launch_region(game)], None)?;
    if account == "failed" {
        bail!("token helper could not take out the game account");
    }
    if let Some(s) = login.filter(|s| account != "none" && (s.licenses.is_empty() || s.licenses.iter().any(|l| l.name == account))) {
        write_choice(&s.account_id, BEFORE_TEST, &account)?;
    }
    Ok(())
}

/// Sets the region the game signs in at, as `keep_versions_apart` does, and leaves a live version's game account alone.
pub fn set_region(game: &Game, name: &str) -> Result<()> {
    let s = account_login(game, name);
    if crate::catalog::is_test_realm(&game.product) {
        return ask_in_game(game, s.as_ref());
    }
    let region = launch_region(game);
    // A development build started since took it out.
    let back = s.and_then(|s| s.before_test()).filter(|a| valid_game_account(a) && matches!(game_account(game), Ok(None)));
    let values: Vec<(&str, &str)> = [("REGION", region.as_str())].into_iter().chain(back.as_deref().map(|a| ("GAME_ACCOUNT", a))).collect();
    set_values(game, &values)
}

/// Run before starting a game that logs in with the saved login: the service wants a fresh token, so make one. True
/// when one was stored. Returns what went wrong when it cannot; the game can still be started with the token on file.
pub fn prepare_launch(game: &Game, name: &str) -> Result<bool> {
    if !game.uses_launcher_login() || !chat_login_saved(&game.region) {
        return Ok(false);
    }
    refresh_game_login(game, name).map(|_| true)
}

/// A login token for the game, made by the service from the app login, as the official client does before it starts one.
pub fn mint_game_token(game: &Game) -> Result<String> {
    let mut creds = chat_credentials(game)?;
    // The account's region, not the game's: the service asks for a security check when the account signs in elsewhere.
    creds.region = region_of(&creds.token);
    let title = crate::bgs::program_code(&launch_key(game)?);
    let t = crate::social::fetch_game_token(creds, title)?;
    parse_token(t.expose())
}

fn append_log(file: &str, line: &str) {
    use std::io::Write;
    let path = logs_dir().join(file);
    // Start over when it gets long.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 64 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// One line in the chat log (`chat.log` in the logs folder), for finding out why a session ended.
pub fn note_chat(line: &str) {
    append_log("chat.log", &redact_tokens(line));
}

/// One line in `import.log`: where games were looked for and what each step found, when the add dialog or an import ran.
pub fn note_import(line: &str) {
    append_log("import.log", &redact_tokens(line));
}

/// One line in `launcher.log`: how the launcher started and how a login went. It is written even when the login
/// window never starts, so a report always has something to go on. Tokens are blanked.
pub fn note_launcher(line: &str) {
    append_log("launcher.log", &redact_tokens(line));
}

/// What the social connection needs to sign in. Chat is a session of its own, so it runs alongside the game.
pub fn chat_credentials(game: &Game) -> Result<crate::social::Credentials> {
    let region = game.region.clone();
    let read = move || std::fs::read_to_string(app_login(&region)?).ok();
    let token = parse_token(&read().context("not logged in")?).context("the saved login cannot be read")?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let build = rt.block_on(crate::update::remote_version(&game.region, "bna")).map(|v| u64::from(v.build_id)).unwrap_or(0);
    let source: std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync> = std::sync::Arc::new(move || read().and_then(|t| parse_token(&t).ok()));
    // The service sometimes wants a web security check; the login window answers it.
    // The check ends with a fresh token; keep it, so the next sign-in is not asked again at once.
    let region = game.region.clone();
    let challenge: crate::social::Challenge = std::sync::Arc::new(move |url| {
        let started = std::time::Instant::now();
        let age = app_login(&region).and_then(|p| std::fs::metadata(p).ok()?.modified().ok()?.elapsed().ok()).map_or(0, |a| a.as_secs() / 60);
        note_chat(&format!("security check on {}, the saved login is {age} min old", url.split('/').nth(2).unwrap_or_default()));
        let fresh = web_check(url)?;
        note_chat(&format!("security check done in {:.0}s ({})", started.elapsed().as_secs_f32(), if started.elapsed().as_secs() < 11 { "without the user" } else { "user was asked" }));
        write_chat_token(&region, &fresh)?;
        Ok(fresh)
    });
    let email = saved_account_name(&token);
    Ok(crate::social::Credentials { token, region: game.region.clone(), build, program: crate::bgs::program_code("App"), platform: "Win".into(), locale: locales_of(game).0, challenge: Some(challenge), email, token_source: Some(source) })
}

/// Whether this game or another version of it runs, whoever started it. Looks at every process.
pub fn version_running(game: &Game) -> bool {
    let cfg = crate::config::Config::load(&crate::config::config_path()).unwrap_or_default();
    !crate::update::running_in(version_folders(&cfg, game).into_iter()).is_empty()
}

fn version_folders<'a>(cfg: &'a crate::config::Config, game: &'a Game) -> Vec<&'a Path> {
    let family = crate::catalog::family_id(&game.product);
    let others = cfg.games.values().filter(|g| crate::catalog::family_id(&g.product) == family);
    others.chain([game]).map(|g| g.root.as_path()).collect()
}

fn refuse_while_running(game: &Game) -> Result<()> {
    if version_running(game) {
        bail!("close the game first: looking up accounts is a game session of its own");
    }
    Ok(())
}

/// Stores a login token for `lookup_account`, which is refused while a version runs: then that one's region stays too.
pub fn store_for_lookup(game: &Game, name: &str, token: &str) -> Result<()> {
    let token = parse_token(token)?;
    in_turn(game, || {
        refuse_while_running(game)?;
        store_game_token(game, name, &token).map(|_| ())
    })
}

/// Asks the game service who the saved login belongs to and which WoW licenses the account has, and remembers the answer.
///
/// This is a game session of its own, so it is refused while the game or another version of it runs.
pub fn lookup_account(game: &Game, name: &str) -> Result<Saved> {
    // It would sign in on the live servers, whose licenses a development build does not play with.
    if crate::catalog::is_test_realm(&game.product) {
        bail!("a test version (PTR, beta) asks for its game account in the game");
    }
    refuse_while_running(game)?;
    let mut saved = account_login(game, name).context("not logged in")?;
    let token = match export_token(game) {
        Ok(t) => t,
        // This game has no game login of its own yet: the app login makes one.
        Err(_) if chat_login_saved(&game.region) => {
            store_for_lookup(game, name, &mint_game_token(game)?)?;
            export_token(game)?
        }
        Err(e) => return Err(e),
    };
    let key = launch_key(game)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let build = rt.block_on(crate::update::remote_version(&game.region, &game.product))?.build_id;
    let (locale, _) = locales_of(game);
    let ask = |token: &str| {
        // Getting here can take minutes, and a game may have started meanwhile.
        refuse_while_running(game)?;
        rt.block_on(crate::bgs::lookup(
            &game.region,
            &crate::bgs::Params { token, build: u64::from(build), program: crate::bgs::program_code(&key), platform: "Wn64", locale: &locale, region_id: crate::bgs::endpoint(&game.region)?.1 },
        ))
    };
    let found = match ask(&token) {
        // The saved game login went stale; the app login can make a new one.
        Err(e) if e.downcast_ref::<crate::bgs::SecurityCheck>().is_some() && chat_login_saved(&game.region) => {
            store_for_lookup(game, name, &mint_game_token(game)?)?;
            ask(&export_token(game)?)?
        }
        Err(e) if e.downcast_ref::<crate::bgs::SecurityCheck>().is_some() => bail!("the saved game login has expired; log in again"),
        r => r?,
    };
    if found.account_id != saved.account_id {
        bail!("the service reports a different account than the saved login");
    }
    saved.battletag = found.battletag;
    saved.licenses = found.licenses;
    saved.key = key.clone();
    write_saved(name, &saved)?;
    Ok(saved)
}

pub fn clear_login(game: &Game, _name: &str) -> Result<()> {
    let key = launch_key(game)?;
    // A deleted prefix has no login left in it, also when it went while the helper waited.
    let there = || game.prefix.as_ref().is_none_or(|p| p.is_dir());
    if there() {
        match run_helper(game, &["clear", &key], None) {
            Ok(r) if r != "ok" => bail!("token helper could not remove the login"),
            Err(e) if there() => return Err(e),
            _ => {}
        }
    }
    // The one login covers every game, so it goes for all of them.
    clear_app_login();
    Ok(())
}

/// Game account (license) the game logs in with, as the official client stores it, e.g. `WoW2`.
pub fn game_account(game: &Game) -> Result<Option<String>> {
    let r = run_helper(game, &["get", &launch_key(game)?, "GAME_ACCOUNT"], None)?;
    Ok(if r == "none" || r.is_empty() { None } else { Some(r) })
}

fn valid_game_account(name: &str) -> bool {
    !name.is_empty() && name.len() <= 16 && name.chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn set_game_account(game: &Game, name: &str) -> Result<()> {
    if !valid_game_account(name) {
        bail!("invalid game account name '{name}'");
    }
    set_values(game, &[("GAME_ACCOUNT", name)])
}

/// Plain values of the game's `Launch Options` key, all in one run of the helper.
fn set_values(game: &Game, values: &[(&str, &str)]) -> Result<()> {
    let key = launch_key(game)?;
    let args: Vec<&str> = ["set", key.as_str()].into_iter().chain(values.iter().flat_map(|(n, v)| [*n, *v])).collect();
    if run_helper(game, &args, None)? != "ok" {
        bail!("token helper could not store {}", values.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(" and "));
    }
    Ok(())
}

/// License names to offer: the full list from the game service when it was looked up, else what this machine has seen.
/// None for a development build (PTR, beta), which asks for its game account in the game.
pub fn license_names(game: &Game, name: &str, product: &str) -> Vec<String> {
    if crate::catalog::is_test_realm(product) {
        return vec![];
    }
    let s = account_login(game, name);
    match s.as_ref().filter(|s| !s.licenses.is_empty()) {
        Some(s) => s.licenses.iter().map(|l| l.name.clone()).collect(),
        None => account_choices(game, s.as_ref().map(|s| s.account_id.as_str())),
    }
}

fn choices_path() -> PathBuf {
    state_dir().join("license-choices.json")
}

/// Stands in the choices for a product: the license the live versions were set to when a development build took it out.
const BEFORE_TEST: &str = "before-test";

/// Which license each version of the game plays with, by account then product.
fn all_choices() -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    std::fs::read(choices_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

impl Saved {
    /// The licenses a version can be set to play with: none for a development build, which asks for its game account in
    /// the game.
    pub fn licenses_for(&self, product: &str) -> &[crate::bgs::License] {
        if crate::catalog::is_test_realm(product) { &[] } else { &self.licenses }
    }

    /// The license picked for a version, if it still exists. Before the first lookup nothing is known to be gone.
    pub fn choice(&self, product: &str) -> Option<String> {
        if crate::catalog::is_test_realm(product) {
            return None;
        }
        let pick = all_choices().get(&self.account_id)?.get(product)?.clone();
        let list = self.licenses_for(product);
        (list.is_empty() || list.iter().any(|l| l.name == pick)).then_some(pick)
    }

    fn before_test(&self) -> Option<String> {
        all_choices().get(&self.account_id)?.get(BEFORE_TEST).cloned()
    }

    /// The license a version plays with: the one picked, else the one the game is set to (`registry`) or was before a
    /// development build, when it is one of the account's.
    pub fn license_for(&self, product: &str, registry: Option<&str>) -> Option<String> {
        self.choice(product).or_else(|| self.first_known(product, [registry, self.before_test().as_deref()]))
    }

    fn first_known(&self, product: &str, names: [Option<&str>; 2]) -> Option<String> {
        let list = self.licenses_for(product);
        names.into_iter().flatten().find(|n| list.iter().any(|l| l.name == *n)).map(str::to_string)
    }
}

/// Remembers which license a version of the game plays with.
pub fn set_choice(game: &Game, name: &str, product: &str, license: &str) -> Result<()> {
    write_choice(&account_login(game, name).context("not logged in")?.account_id, product, license)
}

fn write_choice(account_id: &str, product: &str, license: &str) -> Result<()> {
    let mut all = all_choices();
    all.entry(account_id.to_string()).or_default().insert(product.to_string(), license.to_string());
    private_state_dir()?;
    std::fs::write(choices_path(), serde_json::to_vec(&all)?)?;
    Ok(())
}

/// Game accounts this machine has seen for the logged-in Battle.net account: `WTF/Account/<id>#<n>` means `WoW<n>`.
pub fn account_choices(game: &Game, account_id: Option<&str>) -> Vec<String> {
    let Some(dir) = Install::open(&game.root).ok().and_then(|i| i.game_dir(&game.product)) else { return vec![] };
    choices_in(&dir.join("WTF").join("Account"), account_id)
}

fn choices_in(account_dir: &std::path::Path, account_id: Option<&str>) -> Vec<String> {
    let mut nums: Vec<u32> = std::fs::read_dir(account_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (id, n) = name.split_once('#')?;
            if !id.chars().all(|c| c.is_ascii_digit()) || account_id.is_some_and(|a| a != id) {
                return None;
            }
            n.parse().ok()
        })
        .collect();
    nums.sort_unstable();
    nums.dedup();
    nums.into_iter().map(|n| format!("WoW{n}")).collect()
}

/// Asks the helper whether a token is stored and decryptable; never returns the token.
pub fn check_login(game: &Game) -> Result<String> {
    run_helper(game, &["check", &launch_key(game)?], None)
}

/// The helper that draws web pages for the launcher's own news and shop pages (`bnet-client-web`).
pub fn web_helper() -> Option<PathBuf> {
    let sibling = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("bnet-client-web")));
    sibling.filter(|p| p.is_file()).or_else(|| std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("bnet-client-web")).find(|c| c.is_file())))
}

/// The folder holding the web profile (cookies) shared by the login window and the launcher's web pages.
pub fn web_profile() -> Result<PathBuf> {
    webview_profile_dir()
}

/// The login-window helper: `BNET_CLIENT_LOGIN_BIN`, else next to this executable, else on PATH.
pub fn webview_helper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BNET_CLIENT_LOGIN_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let sibling = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("bnet-client-login")));
    sibling.filter(|p| p.is_file()).or_else(|| std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("bnet-client-login")).find(|c| c.is_file())))
}

/// The login window's browser profile (owner-only). It keeps the Battle.net web session, as the official client does,
/// so the service's periodic security check can pass without asking again. Logging out deletes it.
fn webview_profile_dir() -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = state_dir().join("webview");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Where the login window helper writes its diagnostic trail.
pub fn webview_log_path() -> PathBuf {
    logs_dir().join("login-webview.log")
}

/// Blanks login tokens in a log text, so a log can be shared: `ST=...` values and bare `EU-<32 hex>-<digits>` tokens.
fn redact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("ST=") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        out.push_str("<token>");
        let end = tail.find(|c: char| c == '&' || c == '#' || c == '"' || c == '\'' || c.is_whitespace()).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out.split_inclusive(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '=' || c == '&')
        .map(|w| {
            let body = w.trim_end_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '=' || c == '&');
            if parse_token(body).is_ok() && !body.contains("://") { w.replacen(body, "<token>", 1) } else { w.to_string() }
        })
        .collect()
}

/// Shows Blizzard's login page in a window and returns the token once the page redirects to `localhost:0`.
/// No browser is involved, so the restricted port never matters.
pub fn web_login(url: &str) -> Result<String> {
    run_login_window(url, false, crate::device::description())
}

/// Like `web_login`, for a security check: the window stays hidden unless the page needs the user.
pub fn web_check(url: &str) -> Result<String> {
    run_login_window(url, true, crate::device::description())
}

fn run_login_window(url: &str, silent: bool, device: Option<String>) -> Result<String> {
    let helper = webview_helper().context("login window helper (bnet-client-login) not found")?;
    private_state_dir()?;
    let mut cmd = std::process::Command::new(helper);
    if silent {
        cmd.arg("--silent");
    }
    if let Some(d) = device {
        cmd.env("BNET_CLIENT_LOGIN_DEVICE", d);
    }
    // Whatever the toolkit complains about goes into the same log as the helper's own notes: when the window
    // stays blank on someone's machine, that is the only trace.
    let log = webview_log_path();
    let _ = std::fs::write(&log, "");
    let stderr = std::fs::OpenOptions::new().append(true).open(&log).map(std::process::Stdio::from).unwrap_or_else(|_| std::process::Stdio::null());
    let out = cmd
        .arg(url)
        .env("BNET_CLIENT_LOGIN_LOG", &log)
        .env("BNET_CLIENT_LOGIN_DATA", webview_profile_dir()?)
        .stdin(std::process::Stdio::null())
        .stderr(stderr)
        .output()
        .context("starting the login window")?;
    if let Ok(text) = std::fs::read_to_string(&log) {
        let _ = std::fs::write(&log, redact_tokens(&text));
    }
    // A captured token counts even if the helper then exited badly.
    let address = String::from_utf8_lossy(&out.stdout);
    if let Ok(t) = parse_token(&address) {
        save_account_name(&address);
        return Ok(t);
    }
    if out.status.code() == Some(4) {
        return Err(WindowClosed.into());
    }
    bail!("the login window ended without a login ({}), see {}", out.status, webview_log_path().display())
}

/// The user closed the login window (the helper's exit code 4).
#[derive(Debug)]
pub struct WindowClosed;
impl std::fmt::Display for WindowClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the login window was closed")
    }
}
impl std::error::Error for WindowClosed {}

/// Opens a site in a window of its own that keeps the login window's cookies, so Battle.net sites know who is logged in.
pub fn open_web_window(url: &str, title: &str) -> Result<()> {
    let helper = webview_helper().context("window helper (bnet-client-login) not found")?;
    private_state_dir()?;
    std::process::Command::new(helper)
        .args(["--browse", "--title", title, url])
        .env("BNET_CLIENT_LOGIN_DATA", webview_profile_dir()?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("starting the window")?;
    Ok(())
}

/// Opens the login page in the default browser (any browser works); `BNET_CLIENT_BROWSER` overrides the command.
pub fn open_browser(url: &str) {
    let bin = std::env::var("BNET_CLIENT_BROWSER").ok().filter(|b| !b.is_empty()).unwrap_or_else(|| "xdg-open".into());
    let mut cmd = std::process::Command::new(bin);
    cmd.arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    launch::leave_appimage(&mut cmd);
    let _ = cmd.spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "EU-0123456789abcdef0123456789abcdef-123456789";

    #[test]
    fn a_running_version_in_another_folder_counts() {
        let mut cfg: crate::config::Config = toml::from_str("[games]\nwow = { product = \"wow\", root = \"/games/wow\", region = \"eu\" }\nera = { product = \"wow_classic_era\", root = \"/games/era\", region = \"eu\" }\nd4 = { product = \"fenris\", root = \"/games/d4\", region = \"eu\" }\n").unwrap();
        let era = cfg.games.remove("era").unwrap();
        assert_eq!(version_folders(&cfg, &era), [Path::new("/games/wow"), Path::new("/games/era")]);
    }

    #[test]
    fn a_late_answer_does_not_count_for_the_next_call() {
        let d = tempfile::tempdir().unwrap();
        let first = new_answer_file(d.path());
        let (ended, other) = (d.path().join("helper-out-4294967295.txt"), d.path().join("helper-out-1-0.txt"));
        for f in [&first, &ended, &other] {
            std::fs::write(f, "EU-token\n").unwrap();
        }
        let second = new_answer_file(d.path());
        assert_ne!(first, second);
        assert!(!first.exists() && !second.exists() && !ended.exists());
        assert!(other.exists(), "another launcher or the command line waits for it");
    }

    #[test]
    fn the_helpers_answer_is_taken_while_proton_still_runs() {
        let d = tempfile::tempdir().unwrap();
        let (out, log) = (d.path().join("out"), d.path().join("log"));
        let run = |script: &str| {
            let child = std::process::Command::new("sh").args(["-c", script]).current_dir(d.path()).spawn().unwrap();
            helper_answer(child, &out, &log, Duration::from_secs(3))
        };
        // Another game keeps the prefix in use.
        let start = std::time::Instant::now();
        assert_eq!(run("printf Wo > out; sleep 1; printf 'W2\\r\\n' >> out; exec sleep 60").unwrap(), "WoW2", "not half of it");
        assert!(start.elapsed() < Duration::from_secs(30));
        assert!(!out.exists(), "the next one must not read it");
        assert!(run("exec sleep 60").unwrap_err().to_string().contains("timed out"));
        assert!(run("exit 3").unwrap_err().to_string().contains("failed"));
    }

    #[test]
    fn logs_never_keep_a_login_token() {
        let text = format!("load http://localhost:0/?ST={TOKEN}&x=1 failed\nGTK said {TOKEN} once\nexit 0: token captured\n");
        let clean = redact_tokens(&text);
        assert!(!clean.contains("0123456789abcdef"), "{clean}");
        assert!(clean.contains("x=1 failed") && clean.contains("exit 0: token captured"), "{clean}");
    }

    #[test]
    fn the_newest_login_is_used_everywhere_but_in_china() {
        let d = tempfile::tempdir().unwrap();
        for (region, age) in [("eu", 100), ("us", 50), ("cn", 0)] {
            let f = std::fs::File::create(d.path().join(format!("chat-{region}.token"))).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        }
        let names = |region: &str| app_logins_in(d.path(), region).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        for region in ["eu", "US", "kr"] {
            assert_eq!(names(region), ["chat-us.token", "chat-eu.token"], "{region}");
        }
        assert_eq!(names("CN"), ["chat-cn.token"]);
        assert!(same_accounts("us", "EU") && same_accounts("CN", "cn") && !same_accounts("cn", "eu"));
        chat_logout_in(d.path(), "kr");
        assert!(names("us").is_empty(), "a failed login leaves none behind, whichever region it was saved for");
        assert_eq!(names("CN"), ["chat-cn.token"]);
    }

    #[test]
    fn a_token_names_its_region_and_saved_logins_are_found_by_file_name() {
        assert_eq!(region_of(TOKEN), "eu");
        assert_eq!(region_of("US-0123456789abcdef0123456789abcdef-1"), "us");
        let d = tempfile::tempdir().unwrap();
        for f in ["chat-us.token", "chat-eu.tmp", "login-wow.json", "account-name", "chat.log"] {
            std::fs::write(d.path().join(f), "x").unwrap();
        }
        assert_eq!(app_logins_in(d.path(), "us"), [d.path().join("chat-us.token")]);
        assert!(app_logins_in(&d.path().join("missing"), "us").is_empty());
        std::fs::create_dir_all(d.path().join("webview")).unwrap();
        clear_app_login_in(d.path());
        let mut left: Vec<String> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["chat-eu.tmp", "chat.log"], "tokens, saved logins and the web session go; logs stay");
    }

    #[test]
    fn the_helper_does_not_make_a_deleted_prefix_anew() {
        let d = tempfile::tempdir().unwrap();
        let prefix = d.path().join("pfx");
        let game = Game { product: "wow".into(), root: d.path().join("WoW"), prefix: Some(prefix.clone()), ..Game::default() };
        let e = run_helper(&game, &["get"], None).unwrap_err().to_string();
        assert!(!prefix.exists() && (HELPER.is_empty() || e.contains("not installed")), "{e}");
    }

    #[test]
    fn the_account_name_is_read_from_the_login_and_kept_for_its_account_only() {
        let at = |q: &str| account_name(&format!("http://localhost:0/?ST={TOKEN}{q}"));
        assert_eq!(at("&accountName=Some.One%2Bwow%40Example.com&rememberMe=true").as_deref(), Some("some.one+wow@example.com"));
        assert_eq!(at(""), None);
        assert_eq!(at("&accountName="), None);
        assert_eq!(at("&accountName=a%0Ab"), None);
        assert_eq!(account_name(TOKEN), None, "a bare token names nobody");
        assert_eq!(name_for("123456789 a@b.c", TOKEN).as_deref(), Some("a@b.c"));
        assert_eq!(name_for("987654321 a@b.c", TOKEN), None, "another account's name does not go with this token");
    }

    #[test]
    fn parses_token_from_redirect_or_bare() {
        assert_eq!(parse_token(TOKEN).unwrap(), TOKEN);
        assert_eq!(parse_token(&format!("http://localhost:0/?ST={TOKEN}&x=1")).unwrap(), TOKEN);
        assert_eq!(parse_token(&format!("  http://localhost:0/?foo=1&ST={TOKEN}#frag\n")).unwrap(), TOKEN);
    }

    #[test]
    fn web_login_reads_token_from_helper_output() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let ok = d.path().join("ok.sh");
        std::fs::write(&ok, format!("#!/bin/sh\necho 'http://localhost:0/?ST={TOKEN}&x=1'\n")).unwrap();
        let failed = d.path().join("failed.sh");
        std::fs::write(&failed, "#!/bin/sh\nexit 1\n").unwrap();
        let closed = d.path().join("closed.sh");
        std::fs::write(&closed, "#!/bin/sh\nexit 4\n").unwrap();
        for f in [&ok, &failed, &closed] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let login = || run_login_window("https://x", false, None);
        // The env var is process-wide, so all cases share one test.
        unsafe { std::env::set_var("BNET_CLIENT_LOGIN_BIN", &ok) };
        assert_eq!(login().unwrap(), TOKEN);
        unsafe { std::env::set_var("BNET_CLIENT_LOGIN_BIN", &failed) };
        assert!(login().unwrap_err().to_string().contains("without a login"));
        unsafe { std::env::set_var("BNET_CLIENT_LOGIN_BIN", &closed) };
        assert!(login().unwrap_err().is::<WindowClosed>());
        unsafe { std::env::remove_var("BNET_CLIENT_LOGIN_BIN") };
    }

    #[test]
    fn development_builds_sign_in_on_the_test_servers_and_pick_no_license() {
        let l = |id, n: &str| crate::bgs::License { id, name: n.into() };
        let s = Saved { saved_at: 0, account_id: "no-such-account".into(), region: "EU".into(), battletag: None, licenses: vec![l(1, "WoW1"), l(2, "WoW2")], applied: false, key: "WoW".into() };
        let names = |p: &str| s.licenses_for(p).iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("wow"), ["WoW1", "WoW2"]);
        assert!(names("wowt").is_empty() && names("wow_beta").is_empty(), "the live licenses are not the test servers'");
        assert_eq!(s.license_for("wowt", Some("WoW1")), None, "a development build asks for its game account in the game");
        assert_eq!(s.license_for("wow", Some("WoW2")).as_deref(), Some("WoW2"));
        assert_eq!(s.license_for("wow", Some("WoW9")), None, "a setting that is not one of the live licenses is ignored");
        // A development build takes the setting out; a live version gets back what it was.
        assert_eq!(s.first_known("wow", [None, Some("WoW2")]).as_deref(), Some("WoW2"));
        assert_eq!(s.first_known("wow", [Some("WoW1"), Some("WoW2")]).as_deref(), Some("WoW1"), "one set since counts more");
        assert_eq!(s.first_known("wowt", [Some("WoW1"), Some("WoW2")]), None);
        let region = |product: &str, region: &str| launch_region(&Game { product: product.into(), region: region.into(), ..Game::default() });
        assert_eq!([region("wow", "eu"), region("wowxptr", "eu"), region("wow_classic_ptr", "us"), region("wow_beta", "cn")], ["EU", "XX", "XX", "CXX"]);
    }

    #[test]
    fn a_login_is_stored_when_no_game_starts() {
        let game = Game { product: "wow".into(), root: "/no-such-game".into(), ..Default::default() };
        let turn = crate::launch::start_turn(&game);
        let starting = turn.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let store = std::thread::spawn(move || in_turn(&game, || tx.send(()).unwrap()));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "it would set the region of the game that starts");
        drop(starting);
        store.join().unwrap();
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn license_choices_come_from_wtf_account_dirs() {
        let d = tempfile::tempdir().unwrap();
        for n in ["111#1", "111#3", "111#2", "222#1", "SavedVariables", "111#3.zip", "111#x"] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        assert_eq!(choices_in(d.path(), Some("111")), vec!["WoW1", "WoW2", "WoW3"]);
        assert_eq!(choices_in(d.path(), Some("222")), vec!["WoW1"]);
        assert_eq!(choices_in(d.path(), None), vec!["WoW1", "WoW2", "WoW3"]);
        assert!(choices_in(&d.path().join("missing"), None).is_empty());
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["", "hello", "EU-short-1", "EU-0123456789abcdef0123456789abcdeg-1", "http://localhost:0/?nothing=1", "EU-0123456789abcdef0123456789abcdef-"] {
            assert!(parse_token(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_game_starts_in_the_language_picked_for_it_if_installed() {
        let d = tempfile::tempdir().unwrap();
        let tags = "Windows EU? deDE text?:Windows EU? enUS speech?:Windows EU? enUS text?";
        std::fs::write(d.path().join(".build.info"), format!("Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\neu|1|aa|bb||||||{tags}|||1.0||fenris\n")).unwrap();
        let mut game = Game { product: "fenris".into(), root: d.path().into(), region: "eu".into(), prefix: None, runtime: None, launcher: Default::default(), launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        let default = crate::fresh::default_locale(&crate::modify::locales_in(tags, "text"));
        assert_eq!(locales_of(&game), (default.clone(), "enUS".into()));
        assert_eq!(locales_to_keep(&game, tags), ("deDE,enUS".into(), "enUS".into()), "one set elsewhere stays");
        assert_eq!(locales_to_keep(&game, ""), ("any".into(), "any".into()));
        for l in ["deDE", "enUS"] {
            game.locale = Some(l.into());
            assert_eq!(locales_of(&game), (l.into(), "enUS".into()));
            assert_eq!(locales_to_keep(&game, tags), ("-".into(), "enUS".into()));
        }
        game.locale = Some("frFR".into());
        game.speech = Some("deDE".into());
        assert_eq!(locales_of(&game), (default, "enUS".into()), "neither is installed");
        assert_eq!(locales_to_keep(&game, tags), ("deDE,enUS".into(), "enUS".into()));
    }

    #[test]
    fn login_url_per_region() {
        assert_eq!(login_url("eu", "WoW"), "https://eu.battle.net/login/en/?externalChallenge=login&app=WoW");
        assert_eq!(login_url("CN", "WoW"), "https://account.battlenet.com.cn/login/en/?externalChallenge=login&app=WoW");
    }
}
