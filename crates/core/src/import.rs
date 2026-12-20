//! Finds Blizzard games in the libraries of Faugus and Lutris, with what they know about running them: the Wine
//! prefix, the Proton runner, environment variables and arguments.
use crate::install::{faugus_games_files, prefix_of, scan_folder};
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
const SKIPPED_ENV: &[&str] = &["WINEPREFIX", "PROTONPATH", "GAMEID", "STORE", "STEAM_COMPAT_DATA_PATH"];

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

/// What an entry stands for: its own install, or for the Battle.net client the installs inside its prefix.
fn installs_of(source: Source, e: &Entry, log: &mut dyn FnMut(String)) -> Vec<Imported> {
    let client = e.exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("battle.net.exe"));
    let make = |root: PathBuf, title: String| Imported {
        source,
        title,
        prefix: e.prefix.clone().or_else(|| prefix_of(&root)),
        runner: e.runner.clone(),
        env: e.env.clone(),
        // The client's arguments are the client's (`--in-process-gpu`, `--exec=...`), not a game's.
        args: if client { vec![] } else { e.args.clone() },
        root,
    };
    if client {
        let Some(prefix) = &e.prefix else {
            log(format!("{}: \"{}\" is the Battle.net client but has no prefix to look inside", source.name(), e.title));
            return vec![];
        };
        log(format!("{}: \"{}\" is the Battle.net client, looking for games inside its prefix {}", source.name(), e.title, prefix.display()));
        let found = scan_folder(prefix);
        log(format!("{}: {} installs inside it", source.name(), found.len()));
        return found
            .into_iter()
            .map(|f| {
                let title = f.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                make(f.root, title)
            })
            .collect();
    }
    let root = e.exe.ancestors().skip(1).find(|a| a.join(".build.info").is_file());
    match root {
        Some(r) => log(format!("{}: \"{}\" runs {}, its install is {}", source.name(), e.title, e.exe.display(), r.display())),
        None => log(format!("{}: \"{}\" runs {}, no install (.build.info) above it: not a Blizzard game, or moved", source.name(), e.title, e.exe.display())),
    }
    root.map(|r| make(r.to_path_buf(), e.title.clone())).into_iter().collect()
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
                if out.iter().any(|o| o.root == found.root) {
                    log(format!("{}: {} was listed already", source.name(), found.root.display()));
                } else {
                    out.push(found);
                }
            }
        }
    }
    log(format!("import: {} installs in all", out.len()));
    out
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
        let env = env_of("WINEPREFIX=/x\nPROTON_ENABLE_WAYLAND=1 __GL_SHADER_DISK_CACHE_SIZE=1073741824\nFOO=\"a b\" gamemoderun %command% 9bad=1");
        assert_eq!(env.keys().map(String::as_str).collect::<Vec<_>>(), ["FOO", "PROTON_ENABLE_WAYLAND", "__GL_SHADER_DISK_CACHE_SIZE"]);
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
}
