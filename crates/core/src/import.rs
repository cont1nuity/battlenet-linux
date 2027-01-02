//! Finds Blizzard games in the libraries of Faugus and Lutris, with what they know about running them: the Wine
//! prefix, the Proton runner, environment variables and arguments.
use crate::install::{Install, faugus_games_files, prefix_of, products_of, scan_folder};
use crate::wire::Msg;
use bnet_ngdp::buildinfo::{BuildInfo, BuildInfoRow};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Faugus,
    Lutris,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Faugus => "Faugus",
            Source::Lutris => "Lutris",
        }
    }
}

/// An install found through another launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub source: Source,
    /// What the launcher calls it, or the folder's name.
    pub title: String,
    /// The install folder (the one with `.build.info`).
    pub root: PathBuf,
    pub prefix: Option<PathBuf>,
    /// The Proton build it ran with, as that launcher names it.
    pub runner: Option<String>,
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
    /// Versions the official client has in this folder whose `.build.info` row it dropped (it does so while a version
    /// waits for an update); `restore_rows` puts them back so this launcher can update and run them.
    pub missing: Vec<BuildInfoRow>,
}

/// One game of the other launcher, before it is traced to an install.
struct Entry {
    title: String,
    exe: PathBuf,
    prefix: Option<PathBuf>,
    runner: Option<String>,
    env: BTreeMap<String, String>,
    args: Vec<String>,
}

/// What the other launcher sets itself, or what means nothing to this one.
const SKIPPED_ENV: &[&str] = &["WINEPREFIX", "PROTONPATH", "STORE", "STEAM_COMPAT_DATA_PATH"];

fn valid_name(k: &str) -> bool {
    !k.is_empty() && !k.starts_with(|c: char| c.is_ascii_digit()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Splits a command line the way a shell does for plain words and quotes.
fn words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None::<char>, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `KEY=value` words of a command line, as variables; other words (`%command%`, `gamemoderun`) are not settings.
fn env_of(line: &str) -> BTreeMap<String, String> {
    words(line)
        .into_iter()
        .filter_map(|w| {
            let (k, v) = w.split_once('=')?;
            (valid_name(k) && !SKIPPED_ENV.contains(&k)).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

fn faugus_entries(home: &Path, log: &mut dyn FnMut(String)) -> Vec<Entry> {
    let files = faugus_games_files(home);
    for f in &files {
        log(format!("Faugus: game list {} {}", f.display(), if f.is_file() { "is there" } else { "is not there" }));
    }
    let Some((file, list)) = files.iter().find_map(|f| Some((f, std::fs::read_to_string(f).ok()?))).and_then(|(f, t)| Some((f, serde_json::from_str::<Value>(&t).ok()?))) else {
        log("Faugus: no readable game list".into());
        return vec![];
    };
    log(format!("Faugus: reading {}", file.display()));
    let text = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let on = |e: &Value, k: &str| e.get(k).is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_str().is_some_and(|s| !s.trim().is_empty())));
    let entries: Vec<Entry> = list
        .as_array()
        .map(|a| a.iter().collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| {
            let exe = text(e, "path");
            if exe.is_empty() {
                log(format!("Faugus: \"{}\" has no program path, skipped", text(e, "title")));
                return None;
            }
            let mut env = env_of(&text(e, "launch_arguments"));
            if on(e, "mangohud") {
                env.entry("MANGOHUD".into()).or_insert_with(|| "1".into());
            }
            let runner = Some(text(e, "runner")).filter(|r| !r.is_empty() && r != "Default" && r != "Linux-Native");
            let prefix = Some(text(e, "prefix")).filter(|p| !p.is_empty()).map(PathBuf::from);
            Some(Entry { title: text(e, "title"), exe: PathBuf::from(exe), prefix, runner, env, args: words(&text(e, "game_arguments")) })
        })
        .collect();
    log(format!("Faugus: {} games in the list", entries.len()));
    entries
}

/// Lutris keeps one YAML file per game; the folders are where its settings say, or the usual ones (also the Flatpak's).
fn lutris_dirs(home: &Path) -> Vec<PathBuf> {
    let flatpak = home.join(".var/app/net.lutris.Lutris");
    vec![home.join(".config/lutris/games"), home.join(".local/share/lutris/games"), flatpak.join("config/lutris/games"), flatpak.join("data/lutris/games")]
}

fn lutris_entries(home: &Path, log: &mut dyn FnMut(String)) -> Vec<Entry> {
    let mut files: Vec<PathBuf> = Vec::new();
    for d in lutris_dirs(home) {
        match std::fs::read_dir(&d) {
            Ok(rd) => {
                let found: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml")).collect();
                log(format!("Lutris: {} has {} game files", d.display(), found.len()));
                files.extend(found);
            }
            Err(_) => log(format!("Lutris: {} is not there", d.display())),
        }
    }
    files.sort();
    let entries: Vec<Entry> = files
        .into_iter()
        .filter_map(|f| {
            let entry = std::fs::read_to_string(&f).ok().and_then(|t| lutris_entry(&t, &f));
            if entry.is_none() {
                log(format!("Lutris: {} skipped (unreadable, or no game with a program in it)", f.display()));
            }
            entry
        })
        .collect();
    log(format!("Lutris: {} games read", entries.len()));
    entries
}

fn lutris_entry(text: &str, file: &Path) -> Option<Entry> {
    let v: Value = serde_yaml_ng::from_str(text).ok()?;
    let game = v.get("game")?;
    let field = |k: &str| game.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let prefix = Some(field("prefix")).filter(|p| p.starts_with('/')).map(PathBuf::from);
    let exe = PathBuf::from(field("exe"));
    // A relative path is inside the prefix.
    let exe = if exe.is_absolute() { exe } else { prefix.as_ref()?.join(exe) };
    let title = v.get("name").and_then(Value::as_str).map(String::from).or_else(|| file.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    let env = v
        .get("system")
        .and_then(|s| s.get("env"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    let value = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => (if *b { "1" } else { "0" }).into(),
                        _ => return None,
                    };
                    // `$GAMEDIR` and friends mean something only inside Lutris.
                    (valid_name(k) && !SKIPPED_ENV.contains(&k.as_str()) && !value.contains('$')).then(|| (k.clone(), value))
                })
                .collect()
        })
        .unwrap_or_default();
    // Lutris runs Wine builds of its own; only a Proton build is something this launcher can use too.
    let runner = v.get("wine").and_then(|w| w.get("version")).and_then(Value::as_str).filter(|n| n.to_lowercase().contains("proton")).map(String::from);
    Some(Entry { title, exe, prefix, runner, env, args: words(&field("args")) })
}

/// The products in the official client's `product.db`, each with its install path (a Windows path such as
/// `W:/Games/World of Warcraft`) and the build it has, as a `.build.info` row. A product install (field 1) has the
/// product code (2), settings (3: install path 1, region 2) and a state (4.1: version 7, installed build config 14,
/// tags 17). The row lacks the CDN keys: an update fills them in.
fn agent_products(data: &[u8]) -> anyhow::Result<Vec<(String, BuildInfoRow)>> {
    let db = Msg::parse(data)?;
    let text = |m: Option<&Msg>, n: u32| m.and_then(|m| m.bytes(n).ok()).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
    Ok(db
        .repeated_bytes(1)?
        .into_iter()
        .filter_map(|p| {
            let p = Msg::parse(p).ok()?;
            let settings = p.message(3).ok()?;
            let base = p.message(4).and_then(|s| s.message(1)).ok();
            let row = BuildInfoRow {
                branch: text(Some(&settings), 2).to_lowercase(),
                active: true,
                build_key: text(base.as_ref(), 14),
                cdn_key: String::new(),
                install_key: None,
                cdn_path: String::new(),
                cdn_hosts: vec![],
                cdn_servers: vec![],
                tags: text(base.as_ref(), 17),
                version: text(base.as_ref(), 7),
                key_ring: None,
                product: text(Some(&p), 2),
            };
            Some((text(Some(&settings), 1), row))
        })
        .collect())
}

/// A Windows path of the prefix as a path here, only when it is there.
fn unix_path(prefix: &Path, win: &str) -> Option<PathBuf> {
    drive_path(prefix, win)?.canonicalize().ok()
}

/// The same through the prefix's drive letters (`dosdevices/w:`), with the links on the way.
pub(crate) fn drive_path(prefix: &Path, win: &str) -> Option<PathBuf> {
    let (drive, rest) = win.split_once(':')?;
    let drive = drive.to_ascii_lowercase();
    if drive.len() != 1 {
        return None;
    }
    let mut p = prefix.join("dosdevices").join(format!("{drive}:"));
    if drive == "c" && !p.exists() {
        p = prefix.join("drive_c");
    }
    p.extend(rest.split(['/', '\\']).filter(|c| !c.is_empty()));
    Some(p)
}

/// The installs the official client in `prefix` keeps track of, wherever they are (often another drive), each with
/// the versions in it that its `.build.info` lost.
fn agent_installs(prefix: &Path, log: &mut dyn FnMut(String)) -> Vec<(PathBuf, Vec<BuildInfoRow>)> {
    let db = prefix.join("drive_c/ProgramData/Battle.net/Agent/product.db");
    let products = match std::fs::read(&db).map_err(anyhow::Error::from).and_then(|d| agent_products(&d)) {
        Ok(p) => p,
        Err(e) => {
            log(format!("client product list {}: {e:#}", db.display()));
            return vec![];
        }
    };
    let mut out: Vec<(PathBuf, Vec<BuildInfoRow>)> = Vec::new();
    for (win, row) in products {
        let Some(root) = unix_path(prefix, &win) else {
            log(format!("client product list: {} in {win}, which is not there", row.product));
            continue;
        };
        // The client's own folders have no `.build.info`; every version of WoW shares one folder.
        let Ok(install) = Install::open(&root) else { continue };
        let i = match out.iter().position(|(r, _)| *r == root) {
            Some(i) => i,
            None => {
                out.push((root.clone(), vec![]));
                out.len() - 1
            }
        };
        let there = !row.product.starts_with("wow") || install.unlisted().contains(&row.product);
        // Diablo IV's `.build.info` leaves the Product cell empty: that row is this product, not a missing one.
        let named = install.info.product(&row.product).is_some() || install.info.rows.iter().any(|r| r.product.is_empty());
        if named || row.product.is_empty() {
            log(format!("client product list: {} in {}", row.product, root.display()));
        } else if row.build_key.is_empty() || !there {
            log(format!("client product list: {} in {} has no build or no game there, skipped", row.product, root.display()));
        } else {
            log(format!("client product list: {} {} in {} is not in its .build.info (waiting for an update), offered", row.product, row.version, root.display()));
            out[i].1.push(row);
        }
    }
    out.retain(|(root, missing)| !missing.is_empty() || !products_of(root).is_empty());
    out
}

/// Writes the rows of `i.missing` into its `.build.info`, once; the old file is kept as `.build.info.bnr-bak` in `Data`, when there is one.
pub fn restore_rows(i: &Imported) -> anyhow::Result<()> {
    let path = i.root.join(".build.info");
    let mut info = BuildInfo::read(&path)?;
    let before = info.rows.len();
    for row in &i.missing {
        if info.product(&row.product).is_none() {
            info.rows.push(row.clone());
        }
    }
    if info.rows.len() > before {
        let _ = std::fs::copy(&path, i.root.join("Data").join(".build.info.bnr-bak"));
        crate::update::write_replace(&path, info.render().as_bytes())?;
    }
    Ok(())
}

/// What an entry stands for: its own install, or for the Battle.net client the installs it knows of.
fn installs_of(source: Source, e: &Entry, log: &mut dyn FnMut(String)) -> Vec<Imported> {
    let client = e.exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("battle.net.exe") || n.eq_ignore_ascii_case("battle.net launcher.exe"));
    let make = |root: PathBuf, title: String, missing: Vec<BuildInfoRow>| Imported {
        source,
        title,
        prefix: e.prefix.clone().or_else(|| prefix_of(&root)),
        runner: e.runner.clone(),
        env: e.env.clone(),
        // The client's arguments are the client's (`--in-process-gpu`, `--exec=...`), not a game's.
        args: if client { vec![] } else { e.args.clone() },
        root,
        missing,
    };
    if client {
        let Some(prefix) = &e.prefix else {
            log(format!("{}: \"{}\" is the Battle.net client but has no prefix to look inside", source.name(), e.title));
            return vec![];
        };
        log(format!("{}: \"{}\" is the Battle.net client, looking for games inside its prefix {}", source.name(), e.title, prefix.display()));
        let mut found: Vec<(PathBuf, Vec<BuildInfoRow>)> = scan_folder(prefix).into_iter().map(|f| (f.root, vec![])).collect();
        for (root, missing) in agent_installs(prefix, log) {
            match found.iter_mut().find(|(r, _)| *r == root) {
                Some(f) => f.1 = missing,
                None => found.push((root, missing)),
            }
        }
        log(format!("{}: {} installs inside it or in its product list", source.name(), found.len()));
        return found
            .into_iter()
            .map(|(root, missing)| {
                let title = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                make(root, title, missing)
            })
            .collect();
    }
    let root = e.exe.ancestors().skip(1).find(|a| a.join(".build.info").is_file());
    match root {
        Some(r) => log(format!("{}: \"{}\" runs {}, its install is {}", source.name(), e.title, e.exe.display(), r.display())),
        None => log(format!("{}: \"{}\" runs {}, no install (.build.info) above it: not a Blizzard game, or moved", source.name(), e.title, e.exe.display())),
    }
    root.map(|r| make(r.to_path_buf(), e.title.clone(), vec![])).into_iter().collect()
}

/// Every Blizzard install the two launchers know about, Faugus first; an install is listed once.
pub fn discover(home: &Path) -> Vec<Imported> {
    discover_with(home, &mut |_| {})
}

/// Same, telling `log` every place it looked in and what it made of each game.
pub fn discover_with(home: &Path, log: &mut dyn FnMut(String)) -> Vec<Imported> {
    let mut out: Vec<Imported> = Vec::new();
    let faugus = faugus_entries(home, log);
    let lutris = lutris_entries(home, log);
    for (source, entries) in [(Source::Faugus, faugus), (Source::Lutris, lutris)] {
        for e in &entries {
            for found in installs_of(source, e, log) {
                if let Some(o) = out.iter_mut().find(|o| o.root == found.root) {
                    log(format!("{}: {} was listed already", source.name(), found.root.display()));
                    // A game's own entry may come before the client that knows of its lost versions.
                    if o.missing.is_empty() {
                        o.missing = found.missing;
                    }
                } else {
                    out.push(found);
                }
            }
        }
    }
    log(format!("import: {} installs in all", out.len()));
    out
}

/// The product configuration the official client in `prefix` last fetched for `product` (its executable and
/// launch arguments), from the client's cache: the newest `version-<product>-<n>` list names it for each region.
pub fn client_product_info(prefix: &Path, product: &str, region: &str) -> Option<crate::fresh::ProductInfo> {
    let cache = ["drive_c", "pfx/drive_c"].iter().map(|d| prefix.join(d).join("ProgramData/Battle.net/Agent/data/cache")).find(|c| c.is_dir())?;
    let lead = format!("version-{product}-");
    let newest = std::fs::read_dir(&cache).ok()?.filter_map(|e| e.ok()?.file_name().to_str()?.strip_prefix(&lead)?.parse::<u64>().ok()).max()?;
    let versions = bnet_ngdp::patch::parse_versions(&std::fs::read_to_string(cache.join(format!("{lead}{newest}"))).ok()?).ok()?;
    let hash = versions.iter().find(|v| v.region == region).or(versions.first())?.product_config.clone()?;
    if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    crate::fresh::ProductInfo::parse(&std::fs::read(cache.join(&hash[..2]).join(&hash[2..4]).join(&hash)).ok()?).ok()
}

/// Gives each game but WoW that has no executable yet (one added from another launcher) the executable and arguments
/// a fresh install gets, from the official client's cache in its prefix. True when any game changed.
pub fn fill_from_client(cfg: &mut crate::config::Config) -> bool {
    let mut any = false;
    // WoW's arguments are shared by all its versions and its executables are known; every other family is one product.
    for g in cfg.games.values_mut().filter(|g| g.exe.is_none() && !g.product.starts_with("wow")) {
        let Some(info) = g.prefix.as_deref().and_then(|p| client_product_info(p, &g.product, &g.region)) else { continue };
        any |= set_exe(g, cfg.game_settings.get_mut(&g.product), &info);
    }
    any
}

/// Gives a game and the settings of its kind the executable and arguments in `info`. True when it names an executable.
pub fn set_exe(game: &mut crate::config::Game, settings: Option<&mut crate::config::GameSettings>, info: &crate::fresh::ProductInfo) -> bool {
    if info.exe.is_none() {
        return false;
    }
    game.exe = info.exe.clone();
    for args in std::iter::once(&mut game.args).chain(settings.map(|s| &mut s.args)) {
        // Settings outlive a game that is removed, so they can have the arguments from the last time.
        if !args.starts_with(&info.args) {
            args.splice(0..0, info.args.iter().cloned());
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(root: &Path) {
        std::fs::create_dir_all(root.join("_retail_")).unwrap();
        std::fs::write(root.join("_retail_/.flavor.info"), "Product Flavor!STRING:0\nwow\n").unwrap();
        let header = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
        std::fs::write(root.join(".build.info"), format!("{header}\neu|1|aa|cdn||0|tpr/x|h|s|tags||t|1.0||wow\n")).unwrap();
    }

    #[test]
    fn words_and_variables_are_read_like_a_shell_does() {
        assert_eq!(words(r#"-a "b c" 'd e' "" f"#), ["-a", "b c", "d e", "", "f"]);
        let env = env_of("WINEPREFIX=/x\nGAMEID=umu-wow PROTON_ENABLE_WAYLAND=1 __GL_SHADER_DISK_CACHE_SIZE=1073741824\nFOO=\"a b\" gamemoderun %command% 9bad=1");
        assert_eq!(env.keys().map(String::as_str).collect::<Vec<_>>(), ["FOO", "GAMEID", "PROTON_ENABLE_WAYLAND", "__GL_SHADER_DISK_CACHE_SIZE"]);
        assert_eq!(env["FOO"], "a b");
    }

    #[test]
    fn faugus_games_lead_to_their_installs_and_the_client_lends_its_settings() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let prefix = home.join("Faugus/battlenet");
        install(&prefix.join("drive_c/Program Files (x86)/World of Warcraft"));
        let own = home.join("Games/Diablo");
        install(&own);
        let json = serde_json::json!([
            {"title": "Battle.net", "path": prefix.join("drive_c/Program Files (x86)/Battle.net/Battle.net.exe"), "prefix": prefix,
             "launch_arguments": "WINEPREFIX=/ignored\nPROTON_ENABLE_WAYLAND=1\nOBS_VKCAPTURE=1", "game_arguments": "--in-process-gpu", "mangohud": "", "runner": "Proton-GE Latest"},
            {"title": "Diablo", "path": own.join("_retail_/Wow.exe"), "prefix": home.join("Faugus/diablo"), "launch_arguments": "", "game_arguments": "-console", "mangohud": "MANGOHUD=1", "runner": "Default"},
            {"title": "EA App", "path": home.join("Faugus/ea/drive_c/EA.exe"), "prefix": home.join("Faugus/ea"), "launch_arguments": "", "game_arguments": ""},
        ]);
        std::fs::create_dir_all(home.join(".local/share/faugus-launcher")).unwrap();
        std::fs::write(home.join(".local/share/faugus-launcher/games.json"), json.to_string()).unwrap();
        let found = discover(home);
        assert_eq!(found.len(), 2, "the EA App has nothing of Blizzard's: {found:?}");
        let wow = &found[0];
        assert_eq!((wow.title.as_str(), wow.source), ("World of Warcraft", Source::Faugus));
        assert_eq!(wow.prefix.as_deref(), Some(prefix.as_path()));
        assert_eq!(wow.runner.as_deref(), Some("Proton-GE Latest"));
        assert_eq!(wow.env.keys().map(String::as_str).collect::<Vec<_>>(), ["OBS_VKCAPTURE", "PROTON_ENABLE_WAYLAND"]);
        assert!(wow.args.is_empty(), "the client's own arguments are not the game's");
        let own = &found[1];
        assert_eq!((own.title.as_str(), own.runner.clone(), own.args.clone()), ("Diablo", None, vec!["-console".to_string()]));
        assert_eq!(own.env.get("MANGOHUD").map(String::as_str), Some("1"));
    }

    #[test]
    fn the_clients_product_list_leads_to_games_on_other_drives() {
        use crate::wire::Writer;
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let prefix = home.join("Games/battlenet");
        let games = home.join("mnt/Games");
        install(&games.join("World of Warcraft"));
        install(&games.join("Overwatch"));
        // Diablo IV leaves the Product cell of its only row empty
        install(&games.join("Diablo IV"));
        let d4 = std::fs::read_to_string(games.join("Diablo IV/.build.info")).unwrap().replace("|wow\n", "|\n");
        std::fs::write(games.join("Diablo IV/.build.info"), d4).unwrap();
        // classic is installed but waits for an update, so the client took its row out of `.build.info`
        let classic = games.join("World of Warcraft/_classic_");
        std::fs::create_dir_all(&classic).unwrap();
        std::fs::write(classic.join(".flavor.info"), "Product Flavor!STRING:0\nwow_classic\n").unwrap();
        std::fs::write(classic.join("WowClassic.exe"), "").unwrap();
        // the PTR was uninstalled and left its settings
        let ptr = games.join("World of Warcraft/_ptr_");
        std::fs::create_dir_all(ptr.join("WTF")).unwrap();
        std::fs::write(ptr.join(".flavor.info"), "Product Flavor!STRING:0\nwowt\n").unwrap();
        std::fs::create_dir_all(prefix.join("drive_c/ProgramData/Battle.net/Agent")).unwrap();
        std::fs::create_dir_all(prefix.join("dosdevices")).unwrap();
        std::os::unix::fs::symlink(home.join("mnt"), prefix.join("dosdevices/w:")).unwrap();
        let mut db = Writer::default();
        let products = [
            ("bna", "C:/Program Files (x86)/Battle.net", ""),
            ("wow", "W:/Games/World of Warcraft", "aa"),
            ("wow_classic", "W:/Games/World of Warcraft", "cc"),
            ("wowt", "W:/Games/World of Warcraft", "dd"),
            ("pro", "W:\\Games\\Overwatch", "ee"),
            ("fenris", "W:/Games/Diablo IV", "aa"),
            ("gone", "W:/Games/Gone", "ff"),
        ];
        for (code, path, build) in products {
            db.message(1, |p| {
                p.string(1, code);
                p.string(2, code);
                p.message(3, |s| {
                    s.string(1, path);
                    s.string(2, "eu");
                });
                p.message(4, |s| {
                    s.message(1, |b| {
                        b.varint(1, 1);
                        b.string(7, "5.5.4.1");
                        b.string(14, build);
                        b.string(17, "Windows x86_64 EU? enUS speech?:Windows x86_64 EU? enUS text?");
                    })
                });
            });
        }
        std::fs::write(prefix.join("drive_c/ProgramData/Battle.net/Agent/product.db"), &db.0).unwrap();
        let yml = format!("game:\n  exe: drive_c/Program Files (x86)/Battle.net/Battle.net Launcher.exe\n  prefix: {}\nname: Battle.net\n", prefix.display());
        std::fs::create_dir_all(home.join(".local/share/lutris/games")).unwrap();
        std::fs::write(home.join(".local/share/lutris/games/battle-net.yml"), yml).unwrap();
        let found = discover(home);
        let games = games.canonicalize().unwrap();
        assert_eq!(found.iter().map(|f| f.root.clone()).collect::<Vec<_>>(), [games.join("World of Warcraft"), games.join("Overwatch"), games.join("Diablo IV")]);
        assert!(found[2].missing.is_empty(), "the empty Product cell is fenris");
        assert!(found.iter().all(|f| f.prefix.as_deref() == Some(prefix.as_path())));
        let wow = &found[0];
        assert_eq!(wow.missing.iter().map(|r| (r.product.as_str(), r.build_key.as_str(), r.branch.as_str())).collect::<Vec<_>>(), [("wow_classic", "cc", "eu")], "wowt has no game");
        restore_rows(wow).unwrap();
        restore_rows(wow).unwrap();
        assert_eq!(products_of(&wow.root), ["wow", "wow_classic"]);
        assert_eq!(Install::open(&wow.root).unwrap().info.rows.len(), 2, "written once");
    }

    #[test]
    fn lutris_game_files_are_read_and_an_install_is_listed_once() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let root = home.join("Games/battlenet/drive_c/Program Files (x86)/World of Warcraft");
        install(&root);
        let yml = format!(
            "game:\n  args: ''\n  exe: {}/_retail_/Wow.exe\n  prefix: {}\nname: World of Warcraft\nsystem:\n  env:\n    __GL_SHADER_DISK_CACHE: 1\n    STAGING_SHARED_MEMORY: '1'\n    DXVK_STATE_CACHE_PATH: $GAMEDIR\nwine:\n  version: GE-Proton9-20\n",
            root.display(),
            home.join("Games/battlenet").display()
        );
        std::fs::create_dir_all(home.join(".config/lutris/games")).unwrap();
        std::fs::write(home.join(".config/lutris/games/world-of-warcraft-1.yml"), &yml).unwrap();
        std::fs::write(home.join(".config/lutris/games/world-of-warcraft-2.yml"), &yml).unwrap();
        std::fs::write(home.join(".config/lutris/games/broken.yml"), "not: [valid").unwrap();
        let found = discover(home);
        assert_eq!(found.len(), 1);
        let g = &found[0];
        assert_eq!((g.source, g.title.as_str(), g.runner.as_deref()), (Source::Lutris, "World of Warcraft", Some("GE-Proton9-20")));
        assert_eq!(g.prefix, Some(home.join("Games/battlenet")));
        assert_eq!(g.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(), ["STAGING_SHARED_MEMORY=1", "__GL_SHADER_DISK_CACHE=1"], "numbers become text, $GAMEDIR values stay out");
    }

    #[test]
    fn a_game_from_the_client_gets_the_executable_and_arguments_the_client_uses() {
        use crate::config::{Config, Game, Launcher};
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("drive_c/ProgramData/Battle.net/Agent/data/cache");
        let (old, new) = ("0123456789abcdef0123456789abcdef", "f5e8a99db3a9a2066620c7623cf085c2");
        std::fs::create_dir_all(cache.join("f5/e8")).unwrap();
        let versions = |eu: &str| format!("Region!STRING:0|BuildConfig!HEX:16|CDNConfig!HEX:16|KeyRing!HEX:16|BuildId!DEC:4|VersionsName!String:0|ProductConfig!HEX:16\n## seqn = 1\nus|aa|bb||1|1.0|{old}\neu|aa|bb||1|1.0|{eu}\n");
        std::fs::write(cache.join("version-fenris-9"), versions(old)).unwrap();
        std::fs::write(cache.join("version-fenris-12"), versions(new)).unwrap();
        let config = r#"{"platform":{"win":{"config":{"binaries":{"game":{"launch_arguments":["-sso","-launch"],"relative_path":"Diablo IV.exe"}}}}}}"#;
        std::fs::write(cache.join("f5/e8").join(new), config).unwrap();
        let game = |product: &str| Game { product: product.into(), root: "/g".into(), region: "eu".into(), prefix: Some(d.path().into()), runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec!["-mine".into()], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        let mut cfg = Config::default();
        cfg.games.insert("diablo-iv".into(), game("fenris"));
        cfg.games.insert("wow".into(), game("wow"));
        cfg.apply_settings();
        assert!(fill_from_client(&mut cfg));
        assert!(!fill_from_client(&mut cfg), "once");
        let d4 = &cfg.games["diablo-iv"];
        assert_eq!((d4.exe.as_deref(), crate::login::launch_key(d4).unwrap().as_str()), (Some("Diablo IV.exe"), "Fen"));
        assert_eq!(d4.args, ["-sso", "-launch", "-mine"], "the newest list, for the game's region");
        cfg.apply_settings();
        assert_eq!(cfg.games["diablo-iv"].args, ["-sso", "-launch", "-mine"], "kept in its settings");
        assert_eq!(cfg.games["wow"].exe, None);
        // Removed and added again, it finds its arguments in the settings.
        cfg.games.insert("diablo-iv".into(), game("fenris"));
        cfg.apply_settings();
        assert!(fill_from_client(&mut cfg));
        cfg.apply_settings();
        assert_eq!(cfg.games["diablo-iv"].args, ["-sso", "-launch", "-mine"]);
    }
}
