//! A Blizzard install root: `.build.info`, `Data/`, and one `_flavor_` dir per product.
use anyhow::{Context, Result, bail};
use bnet_ngdp::buildinfo::{BuildInfo, BuildInfoRow};
use std::path::{Path, PathBuf};

pub struct Install {
    pub root: PathBuf,
    pub info: BuildInfo,
}

impl Install {
    pub fn open(root: &Path) -> Result<Self> {
        let path = root.join(".build.info");
        let info = BuildInfo::read(&path).with_context(|| format!("reading {}", path.display()))?;
        Ok(Self { root: root.to_path_buf(), info })
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("Data").join("data")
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
        let rd = std::fs::read_dir(&self.root).ok()?;
        for e in rd.flatten() {
            let p = e.path();
            if let Ok(s) = std::fs::read_to_string(p.join(".flavor.info")) {
                // "Product Flavor!STRING:0\n<product>\n"
                if s.lines().nth(1).map(str::trim) == Some(product) {
                    return Some(p);
                }
            }
        }
        None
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

/// The wine prefix Faugus uses for Battle.net, if it has one: the prefix of its Battle.net entry, else a prefix with the
/// official client inside, else one named "battlenet".
pub fn faugus_battlenet_prefix() -> Option<PathBuf> {
    faugus_battlenet_prefix_in(&std::env::var_os("HOME").map(PathBuf::from)?)
}

fn faugus_battlenet_prefix_in(home: &Path) -> Option<PathBuf> {
    let base = faugus_base(home);
    let is_prefix = |p: &Path| p.join("drive_c").is_dir();
    let games = [home.join(".config/faugus-launcher/games.json"), home.join(".var/app/io.github.Faugus.faugus-launcher/config/faugus-launcher/games.json")];
    let listed = games.iter().find_map(|g| std::fs::read_to_string(g).ok()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).and_then(|v| {
        v.as_array()?.iter().find_map(|e| {
            let field = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_lowercase();
            let is_battlenet = field("path").ends_with("battle.net.exe") || field("title").replace(['.', ' ', '-'], "").contains("battlenet");
            let prefix = PathBuf::from(e.get("prefix")?.as_str()?);
            (is_battlenet && is_prefix(&prefix)).then_some(prefix)
        })
    });
    listed.or_else(|| {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base).ok()?.flatten().map(|e| e.path()).filter(|p| is_prefix(p)).collect();
        dirs.sort();
        let named = dirs.iter().find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("battlenet"))).cloned();
        let with_client = dirs.iter().find(|p| p.join("drive_c/Program Files (x86)/Battle.net").is_dir()).cloned();
        with_client.or(named)
    })
}

/// Install roots (directories with a `.build.info`) in the usual Wine/Faugus/Games locations.
pub fn find_installs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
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
        let Ok(rd) = std::fs::read_dir(&parent) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.join(".build.info").is_file() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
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
