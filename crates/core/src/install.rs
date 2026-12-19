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

/// Install roots (directories with a `.build.info`) in the usual Wine/Faugus/Games locations.
pub fn find_installs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![];
    };
    let mut parents = vec![home.join("Games"), home.join("Games").join("battlenet")];
    for base in [home.join("Faugus"), home.join(".wine")] {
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
