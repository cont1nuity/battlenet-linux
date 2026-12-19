//! TACT text config files (`key = value` lines, `#` comments, blank lines).

use crate::{parse_hex_key, Error, Key};

/// Ordered `key = value` map; values are kept as their raw (space-separated) text.
#[derive(Debug, Clone, Default)]
pub struct Config {
    entries: Vec<(String, String)>,
}

impl Config {
    /// Parse config text. Comments and blank lines are ignored; keys are kept
    /// in first-seen order.
    pub fn parse(text: &str) -> Config {
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                entries.push((key.trim().to_string(), value.trim().to_string()));
            }
        }
        Config { entries }
    }

    /// Raw value string for `key`, if present.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Value for `key` split into its space-separated list of tokens.
    pub fn get_list(&self, key: &str) -> Vec<&str> {
        match self.get(key) {
            Some(v) => v.split_whitespace().collect(),
            None => Vec::new(),
        }
    }
}

/// Parsed build config.
#[derive(Debug, Clone)]
pub struct BuildConfig {
    pub root: Key,
    pub install: (Key, Option<Key>),
    pub download: (Key, Option<Key>),
    pub size: Option<(Key, Option<Key>)>,
    pub encoding: (Key, Key),
    pub patch: Option<Key>,
    pub patch_config: Option<Key>,
    pub build_name: Option<String>,
    pub build_uid: Option<String>,
    /// Values of the `install-size` line (decoded then encoded sizes).
    pub install_sizes: Vec<u64>,
    pub raw: Config,
}

impl BuildConfig {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let raw = Config::parse(text);
        let root = key(&raw, "root")?;
        let install = pair(&raw, "install")?;
        let download = pair(&raw, "download")?;
        let size = if raw.get("size").is_some() {
            Some(pair(&raw, "size")?)
        } else {
            None
        };
        let encoding = pair_req(&raw, "encoding")?;
        let patch = opt_key(&raw, "patch")?;
        let patch_config = opt_key(&raw, "patch-config")?;
        let build_name = raw.get("build-name").map(str::to_string);
        let build_uid = raw.get("build-uid").map(str::to_string);
        let install_sizes = num_list(&raw, "install-size")?;
        Ok(BuildConfig {
            root,
            install,
            download,
            size,
            encoding,
            patch,
            patch_config,
            build_name,
            build_uid,
            install_sizes,
            raw,
        })
    }
}

/// Parsed CDN config.
#[derive(Debug, Clone)]
pub struct CdnConfig {
    pub archives: Vec<Key>,
    pub archives_index_size: Vec<u64>,
    pub archive_group: Option<Key>,
    pub patch_archives: Vec<Key>,
    pub patch_archive_group: Option<Key>,
    pub file_index: Option<Key>,
    pub raw: Config,
}

impl CdnConfig {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let raw = Config::parse(text);
        let archives = key_list(&raw, "archives", true)?;
        let archives_index_size = num_list(&raw, "archives-index-size")?;
        let archive_group = opt_key(&raw, "archive-group")?;
        let patch_archives = key_list(&raw, "patch-archives", false)?;
        let patch_archive_group = opt_key(&raw, "patch-archive-group")?;
        let file_index = opt_key(&raw, "file-index")?;
        Ok(CdnConfig {
            archives,
            archives_index_size,
            archive_group,
            patch_archives,
            patch_archive_group,
            file_index,
            raw,
        })
    }
}

/// Parse a required single-key value.
fn key(raw: &Config, name: &'static str) -> Result<Key, Error> {
    parse_hex_key(raw.get(name).ok_or(Error::MissingKey(name))?.trim())
}

/// Parse an optional single-key value.
fn opt_key(raw: &Config, name: &'static str) -> Result<Option<Key>, Error> {
    match raw.get(name) {
        Some(v) => Ok(Some(parse_hex_key(v.trim())?)),
        None => Ok(None),
    }
}

/// Parse a `(ckey, ekey?)` pair, erroring if the ckey is absent.
fn pair(raw: &Config, name: &'static str) -> Result<(Key, Option<Key>), Error> {
    let list = raw.get_list(name);
    let ckey = parse_hex_key(list.first().copied().ok_or(Error::MissingKey(name))?)?;
    let ekey = match list.get(1) {
        Some(v) => Some(parse_hex_key(v)?),
        None => None,
    };
    Ok((ckey, ekey))
}

/// Parse a `(ckey, ekey)` pair where both keys are required.
fn pair_req(raw: &Config, name: &'static str) -> Result<(Key, Key), Error> {
    let (ckey, ekey) = pair(raw, name)?;
    Ok((ckey, ekey.ok_or(Error::MissingKey(name))?))
}

/// Parse a list of keys (empty when `required` is false and the key is absent).
fn key_list(raw: &Config, name: &'static str, required: bool) -> Result<Vec<Key>, Error> {
    let list = raw.get_list(name);
    if list.is_empty() {
        if required {
            return Err(Error::MissingKey(name));
        }
        return Ok(Vec::new());
    }
    list.iter().map(|v| parse_hex_key(v)).collect()
}

/// Parse a value as a list of u64 numbers.
fn num_list(raw: &Config, name: &'static str) -> Result<Vec<u64>, Error> {
    raw.get_list(name)
        .iter()
        .map(|v| v.parse::<u64>().map_err(|_| Error::InvalidInteger(v.to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parse_is_lenient() {
        let cfg = Config::parse(
            "# comment\n\na = 1\nb = x y z\n\n  c   =   spaced   \n# another\n",
        );
        assert_eq!(cfg.get("a"), Some("1"));
        assert_eq!(cfg.get("b"), Some("x y z"));
        assert_eq!(cfg.get_list("b"), vec!["x", "y", "z"]);
        assert_eq!(cfg.get("c"), Some("spaced"));
        assert_eq!(cfg.get("missing"), None);
        assert_eq!(cfg.get_list("missing"), Vec::<&str>::new());
    }
}
