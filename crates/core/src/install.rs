//! A Blizzard install root: `.build.info`, `Data/`, and one `_flavor_` dir per product.
use anyhow::{Context, Result, bail};
use bnet_ngdp::buildinfo::{BuildInfo, BuildInfoRow};
use std::path::{Path, PathBuf};

pub struct Install {
    pub root: PathBuf,
    pub info: BuildInfo,
}

/// The `.build.info` of the install in `root`. Some games (Diablo IV) leave the Product cell empty; a single-game install
/// names its product in `.product.db` (field 2), and the cell is filled from there. Read it this way, never directly.
pub(crate) fn read_build_info(root: &Path) -> Result<BuildInfo> {
    let path = root.join(".build.info");
    let mut info = BuildInfo::read(&path).with_context(|| format!("reading {}", path.display()))?;
    if info.rows.iter().any(|r| r.product.is_empty()) {
        let own = std::fs::read(root.join(".product.db")).ok().and_then(|d| Some(String::from_utf8_lossy(crate::wire::Msg::parse(&d).ok()?.bytes(2).ok()?).into_owned()));
        for r in info.rows.iter_mut().filter(|r| r.product.is_empty()) {
            r.product = own.clone().unwrap_or_default();
        }
    }
    Ok(info)
}

/// The product whose version has the folder `dir`; none without a mark, an error when that does not say it.
pub(crate) fn marked(dir: &Path) -> Result<Option<String>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mark = dir.join(".flavor.info");
    match std::fs::read_to_string(&mark) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => bail!("{} cannot be read: {e}", mark.display()),
        // "Product Flavor!STRING:0\n<product>\n"
        Ok(s) => match s.lines().nth(1).map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => Ok(Some(p.to_string())),
            None => bail!("{} does not say which version it belongs to", mark.display()),
        },
    }
}

impl Install {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self { root: root.to_path_buf(), info: read_build_info(root)? })
    }

    pub fn row(&self, product: &str) -> Result<&BuildInfoRow> {
        match self.info.product(product) {
            Some(r) => Ok(r),
            None => bail!("product '{product}' is not in {}/.build.info", self.root.display()),
        }
    }

    /// Where the game's files go and its executable lives: the product's flavor directory when it has one, else the root.
    pub fn play_dir(&self, product: &str) -> PathBuf {
        self.game_dir(product).unwrap_or_else(|| self.root.clone())
    }

    /// Directory holding the game executable for `product` (`_retail_` for wow).
    pub fn game_dir(&self, product: &str) -> Option<PathBuf> {
        self.flavors().into_iter().find(|(_, p)| p == product).map(|(dir, _)| dir)
    }

    /// The folders that belong to one version, each with its product; an uninstalled version may leave its own behind.
    pub fn flavors(&self) -> Vec<(PathBuf, String)> {
        let Ok(rd) = std::fs::read_dir(&self.root) else { return vec![] };
        rd.flatten().map(|e| e.path()).filter_map(|p| marked(&p).ok()?.map(|f| (p, f))).collect()
    }

    /// The versions here that `.build.info` does not list with a build: the official client drops those waiting for an
    /// update and some finished ones, and an interrupted update leaves none. One without its game program was uninstalled.
    pub fn unlisted(&self) -> Vec<String> {
        let waits = |(dir, p): &(PathBuf, String)| self.info.product(p).is_none_or(|r| r.build_key.is_empty()) && crate::launch::find_exe(dir, p, None).is_ok();
        let mut out: Vec<String> = self.flavors().into_iter().filter(waits).map(|(_, p)| p).collect();
        out.sort();
        out.dedup();
        out
    }

    /// The tags `game` was installed with, also when the official client has dropped its row since. A row without a build
    /// does not count: earlier versions of this launcher listed every optional part there.
    pub fn tags_of(&self, game: &crate::config::Game) -> Option<String> {
        self.info.product(&game.product).filter(|r| !r.build_key.is_empty()).map(|r| &r.tags).filter(|t| !t.is_empty()).or(game.installed_tags.as_ref()).cloned()
    }

    /// The tags that say which languages `game` has. A version never seen installed gets those of one beside it.
    pub fn language_tags(&self, game: &crate::config::Game) -> Option<String> {
        let rows = self.info.product(&game.product).into_iter().chain(&self.info.rows);
        self.tags_of(game).or_else(|| rows.map(|r| &r.tags).find(|t| !t.is_empty()).cloned())
    }

    /// Whether there is anything of `product` here, finished or not.
    pub fn has(&self, product: &str) -> bool {
        self.info.product(product).is_some() || self.unlisted().iter().any(|p| p == product)
    }
}

/// Where Faugus keeps its prefixes: "default-prefix" of its config (also the Flatpak's), else ~/Faugus.
fn faugus_base(home: &Path) -> PathBuf {
    let configs = [home.join(".config/faugus-launcher/config.ini"), home.join(".var/app/io.github.Faugus.faugus-launcher/config/faugus-launcher/config.ini")];
    let value = |s: &str| {
        s.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "default-prefix").then(|| v.trim().trim_matches('"').to_string())
        })
    };
    configs
        .iter()
        .find_map(|c| std::fs::read_to_string(c).ok().and_then(|s| value(&s)))
        .filter(|v| !v.is_empty())
        .map(|v| match v.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(v),
        })
        .unwrap_or_else(|| home.join("Faugus"))
}

/// Where Faugus keeps its game list: newer versions in the data folder, older ones in the config folder; the Flatpak has both too.
pub fn faugus_games_files(home: &Path) -> Vec<PathBuf> {
    let flatpak = home.join(".var/app/io.github.Faugus.faugus-launcher");
    vec![
        home.join(".local/share/faugus-launcher/games.json"),
        home.join(".config/faugus-launcher/games.json"),
        flatpak.join("data/faugus-launcher/games.json"),
        flatpak.join("config/faugus-launcher/games.json"),
    ]
}

/// The wine prefix Faugus uses for Battle.net, if it has one: the prefix of its Battle.net entry, else a prefix with the
/// official client inside, else one named "battlenet".
pub fn faugus_battlenet_prefix() -> Option<PathBuf> {
    faugus_battlenet_prefix_in(&std::env::var_os("HOME").map(PathBuf::from)?)
}

fn faugus_battlenet_prefix_in(home: &Path) -> Option<PathBuf> {
    faugus_battlenet_prefix_with(home, &mut |_| {})
}

/// Same, telling `log` where it looked and what decided.
pub fn faugus_battlenet_prefix_with(home: &Path, log: &mut dyn FnMut(String)) -> Option<PathBuf> {
    let base = faugus_base(home);
    log(format!("Faugus prefixes: looking in {}", base.display()));
    let is_prefix = |p: &Path| p.join("drive_c").is_dir();
    let files = faugus_games_files(home);
    let readable = files.iter().find(|g| std::fs::read_to_string(g).is_ok());
    log(match readable {
        Some(f) => format!("Faugus game list: {}", f.display()),
        None => format!("Faugus game list: none of {} places has one", files.len()),
    });
    let listed = readable.and_then(|g| std::fs::read_to_string(g).ok()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).and_then(|v| {
        v.as_array()?.iter().find_map(|e| {
            let field = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_lowercase();
            let is_battlenet = field("path").ends_with("battle.net.exe") || field("title").replace(['.', ' ', '-'], "").contains("battlenet");
            let prefix = PathBuf::from(e.get("prefix")?.as_str()?);
            (is_battlenet && is_prefix(&prefix)).then_some(prefix)
        })
    });
    if let Some(p) = &listed {
        log(format!("Faugus Battle.net prefix: {} (the prefix of its Battle.net entry)", p.display()));
        return listed;
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_prefix(p)).collect();
    dirs.sort();
    log(format!("Faugus prefixes found: {}", dirs.len()));
    let named = dirs.iter().find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("battlenet"))).cloned();
    let with_client = dirs.iter().find(|p| p.join("drive_c/Program Files (x86)/Battle.net").is_dir()).cloned();
    let pick = with_client.clone().or(named);
    match &pick {
        Some(p) => log(format!("Faugus Battle.net prefix: {} ({})", p.display(), if with_client.is_some() { "the official client is inside" } else { "named battlenet" })),
        None => log("Faugus Battle.net prefix: none".into()),
    }
    pick
}

/// The products of the install in `root` that are really there: listed in `.build.info` with a build, and for WoW with
/// the folder of their version (`_retail_`, `_classic_`, ...), or waiting for an update. Ordered as the official client
/// lists them.
pub fn products_of(root: &Path) -> Vec<String> {
    let Ok(install) = Install::open(root) else { return vec![] };
    let mut out = install.unlisted();
    for row in install.info.rows.iter().filter(|r| !r.build_key.is_empty()) {
        let there = !row.product.starts_with("wow") || install.game_dir(&row.product).is_some();
        if there && !out.contains(&row.product) {
            out.push(row.product.clone());
        }
    }
    out.sort_by_key(|p| crate::catalog::product_order(p));
    out
}

/// An install folder and what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub root: PathBuf,
    pub products: Vec<String>,
}

/// The installs in a folder the user picked: the folder itself when it is one, else the ones below it. That covers a
/// game's own folder (every version of WoW is in it), a folder of games, and a Wine prefix with games inside.
pub fn scan_folder(path: &Path) -> Vec<Found> {
    let here = |p: &Path| Some(Found { root: p.to_path_buf(), products: products_of(p) }).filter(|f| !f.products.is_empty());
    if path.join(".build.info").is_file() {
        return here(path).into_iter().collect();
    }
    let mut parents = vec![path.to_path_buf()];
    if path.join("drive_c").is_dir() {
        parents = ["Program Files (x86)", "Program Files", "Games"].iter().map(|d| path.join("drive_c").join(d)).collect();
    }
    let mut out: Vec<Found> = Vec::new();
    for parent in parents {
        let Ok(rd) = std::fs::read_dir(&parent) else { continue };
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join(".build.info").is_file()).collect();
        dirs.sort();
        out.extend(dirs.iter().filter_map(|p| here(p)));
    }
    out
}

/// The wine prefix an install sits in (the folder above `drive_c`), when it is inside one.
pub fn prefix_of(root: &Path) -> Option<PathBuf> {
    let around = root.ancestors().find(|a| a.join("drive_c").is_dir())?;
    // Proton is given the folder above, where it keeps this one in "pfx".
    let proton = around.parent().filter(|p| around.ends_with("pfx") && p.join("pfx.lock").exists());
    Some(proton.unwrap_or(around).to_path_buf())
}

/// Install roots (directories with a `.build.info`) in the usual Wine/Faugus/Games locations.
pub fn find_installs() -> Vec<PathBuf> {
    find_installs_with(&mut |_| {})
}

/// Same, telling `log` each folder it looked in and what it found.
pub fn find_installs_with(log: &mut dyn FnMut(String)) -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        log("installs: no home folder to look from".into());
        return vec![];
    };
    let mut parents = vec![home.join("Games"), home.join("Games").join("battlenet")];
    for base in [faugus_base(&home), home.join(".wine")] {
        let mut prefixes = vec![base.clone()];
        if let Ok(rd) = std::fs::read_dir(&base) {
            prefixes.extend(rd.flatten().map(|e| e.path()));
        }
        for pf in prefixes {
            for dir in ["Program Files (x86)", "Program Files"] {
                parents.push(pf.join("drive_c").join(dir));
            }
        }
    }
    let mut out = Vec::new();
    for parent in parents {
        let Ok(rd) = std::fs::read_dir(&parent) else {
            log(format!("installs: {} is not there", parent.display()));
            continue;
        };
        let before = out.len();
        for e in rd.flatten() {
            let p = e.path();
            if p.join(".build.info").is_file() && !out.contains(&p) {
                out.push(p);
            }
        }
        log(format!("installs: looked in {}, {} found", parent.display(), out.len() - before));
    }
    log(format!("installs: {} in all", out.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_faugus_battlenet_prefix() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        assert_eq!(faugus_battlenet_prefix_in(home), None, "no Faugus, no suggestion");
        // Another game's prefix does not count; a prefix named battlenet does.
        std::fs::create_dir_all(home.join("Faugus/other/drive_c")).unwrap();
        assert_eq!(faugus_battlenet_prefix_in(home), None);
        std::fs::create_dir_all(home.join("Faugus/battlenet/drive_c")).unwrap();
        assert_eq!(faugus_battlenet_prefix_in(home), Some(home.join("Faugus/battlenet")));
        // The official client inside a prefix wins over the name.
        std::fs::create_dir_all(home.join("Faugus/other/drive_c/Program Files (x86)/Battle.net")).unwrap();
        assert_eq!(faugus_battlenet_prefix_in(home), Some(home.join("Faugus/other")));
        // The Battle.net entry of Faugus's own game list wins over both, and a moved prefix folder is followed.
        let custom = home.join("elsewhere/bn");
        std::fs::create_dir_all(custom.join("drive_c")).unwrap();
        std::fs::create_dir_all(home.join(".config/faugus-launcher")).unwrap();
        std::fs::write(home.join(".config/faugus-launcher/games.json"), format!(r#"[{{"title":"Elden Ring","prefix":"{0}/Faugus/other"}},{{"title":"Battle.net","path":"/x/Battle.net.exe","prefix":"{1}"}}]"#, home.display(), custom.display())).unwrap();
        assert_eq!(faugus_battlenet_prefix_in(home), Some(custom));
        // A changed default prefix folder is followed too.
        std::fs::remove_file(home.join(".config/faugus-launcher/games.json")).unwrap();
        std::fs::create_dir_all(home.join("Spiele/battlenet/drive_c")).unwrap();
        std::fs::write(home.join(".config/faugus-launcher/config.ini"), "language=en_US\ndefault-prefix=\"~/Spiele\"\n").unwrap();
        assert_eq!(faugus_battlenet_prefix_in(home), Some(home.join("Spiele/battlenet")));
    }

    fn build_info(products: &[(&str, &str)]) -> String {
        let mut t = String::from("Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\n");
        for (product, build) in products {
            t.push_str(&format!("eu|1|{build}|cdn||0|tpr/x|h|s|tags||t|1.0||{product}\n"));
        }
        t
    }

    #[test]
    fn a_game_folder_gives_every_version_that_is_really_there() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("World of Warcraft");
        // retail and forever are installed; the PTR is listed but its folder is gone; classic has no build yet.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".build.info"), build_info(&[("wowf", "bb"), ("wow", "aa"), ("wowt", "cc"), ("wow_classic", "")])).unwrap();
        for (dir, product) in [("_retail_", "wow"), ("_forever_", "wowf")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(".flavor.info"), format!("Product Flavor!STRING:0\n{product}\n")).unwrap();
        }
        assert_eq!(products_of(&root), ["wow", "wowf"], "in the official order, only what is there");
        // One that was uninstalled may leave its folder with the settings.
        std::fs::create_dir_all(root.join("_beta_/WTF")).unwrap();
        std::fs::write(root.join("_beta_/.flavor.info"), "Product Flavor!STRING:0\nwow_beta\n").unwrap();
        let inst = Install::open(&root).unwrap();
        assert_eq!(products_of(&root), ["wow", "wowf"]);
        assert!(!inst.has("wow_beta"));
        // One waiting for an update is not listed, but its program is there.
        std::fs::write(root.join("_beta_/WowB.exe"), "").unwrap();
        assert_eq!(products_of(&root), ["wow", "wowf", "wow_beta"]);
        std::fs::write(root.join(".build.info"), build_info(&[("wow", "aa"), ("wowf", "bb"), ("wow_beta", "")])).unwrap();
        assert_eq!(products_of(&root), ["wow", "wowf", "wow_beta"], "its update was interrupted");
        assert_eq!(Install::open(&root).unwrap().unlisted(), ["wow_beta"], "and it still waits for one");
        assert_eq!(inst.unlisted(), ["wow_beta"]);
        let mut game: crate::config::Game = toml::from_str("product = 'wow_beta'\nroot = '/x'\nregion = 'eu'").unwrap();
        assert_eq!((inst.tags_of(&game), inst.row("wow").unwrap().tags.is_empty()), (None, false), "never seen installed");
        assert_eq!(inst.language_tags(&game).as_ref(), Some(&inst.row("wow").unwrap().tags), "those of a version beside it");
        game.installed_tags = Some("Windows deDE HighRes".into());
        assert_eq!(inst.language_tags(&game), game.installed_tags, "its own go first");
        assert_eq!(inst.tags_of(&game), game.installed_tags, "its row is gone");
        let unfinished = Install::open(&root).unwrap();
        assert!(!unfinished.row("wow_beta").unwrap().tags.is_empty());
        let mut mixed = Install::open(&root).unwrap();
        mixed.info.rows.iter_mut().find(|r| r.product == "wow_beta").unwrap().tags = "Windows frFR".into();
        assert_eq!(mixed.language_tags(&crate::config::Game { installed_tags: None, ..game.clone() }).as_deref(), Some("Windows frFR"), "also from its unfinished row");
        assert_eq!(unfinished.tags_of(&game), game.installed_tags, "an unfinished row may list parts nobody chose");
        game.product = "wow".into();
        assert_eq!(inst.tags_of(&game).as_ref(), Some(&inst.row("wow").unwrap().tags), "what is listed is newer");
        // A copy of the folder and a damaged file add nothing.
        for (dir, product) in [("_beta_ copy", "wow_beta"), ("_old_", "")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(".flavor.info"), format!("Product Flavor!STRING:0\n{product}\n")).unwrap();
            std::fs::write(root.join(dir).join("WowB.exe"), "").unwrap();
        }
        assert_eq!(inst.unlisted(), ["wow_beta"]);
        std::fs::remove_dir_all(root.join("_beta_ copy")).unwrap();
        assert!(inst.has("wow_beta") && inst.has("wowt") && !inst.has("wowxptr"));
        std::fs::remove_dir_all(root.join("_beta_")).unwrap();
        assert_eq!(scan_folder(&root), [Found { root: root.clone(), products: vec!["wow".into(), "wowf".into()] }]);
        // a folder of games and a wine prefix with games inside both lead to the same install
        assert_eq!(scan_folder(d.path()).len(), 1);
        let prefix = d.path().join("pfx");
        let inside = prefix.join("drive_c/Program Files (x86)/World of Warcraft");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::rename(&root, &inside).unwrap();
        let found = scan_folder(&prefix);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].root, inside);
        assert_eq!(prefix_of(&inside), Some(prefix));
        std::fs::write(d.path().join("pfx.lock"), "").unwrap();
        assert_eq!(prefix_of(&inside).as_deref(), Some(d.path()), "made by Proton");
        assert!(scan_folder(&d.path().join("nothing")).is_empty());
    }

    #[test]
    fn an_empty_product_cell_is_named_by_the_product_db() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join(".build.info"), build_info(&[("", "aa")])).unwrap();
        assert_eq!(products_of(root), [""], "nothing to name it by");
        let mut db = crate::wire::Writer::default();
        db.string(1, "fenris");
        db.string(2, "fenris");
        std::fs::write(root.join(".product.db"), &db.0).unwrap();
        assert_eq!(products_of(root), ["fenris"]);
        assert!(Install::open(root).unwrap().row("fenris").is_ok());
    }

    #[test]
    fn game_dir_from_flavor_info() {
        let d = tempfile::tempdir().unwrap();
        let retail = d.path().join("_retail_");
        std::fs::create_dir(&retail).unwrap();
        std::fs::write(retail.join(".flavor.info"), "Product Flavor!STRING:0\nwow\n").unwrap();
        let inst = Install { root: d.path().to_path_buf(), info: BuildInfo { rows: vec![] } };
        assert_eq!(inst.game_dir("wow"), Some(retail));
        assert_eq!(inst.game_dir("wowt"), None);
    }
}
