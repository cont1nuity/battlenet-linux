//! What the official client tells the login page about this PC (its `Device-Id` header), and the random id it is known by.
//!
//! The helper reads it under Proton with the same Windows calls, so it is what the official client would send from here.
//! Every value in it is a short hash.
use crate::config::{Config, Game, config_path};
use crate::login;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Serialize, Deserialize)]
struct Device {
    /// The id in the registry, as hex. Every prefix without one gets it, as games started by the official client share one.
    identity: String,
    description: String,
}

/// Memory, processor and network card change rarely; reading them takes Proton a few seconds.
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

fn file() -> PathBuf {
    login::state_dir().join("device.json")
}

fn saved() -> Option<Device> {
    serde_json::from_slice(&std::fs::read(file()).ok()?).ok()
}

/// The id for prefixes that have none yet.
pub(crate) fn identity() -> Option<String> {
    saved().map(|d| d.identity)
}

/// The value of the `Device-Id` header, or none when Proton cannot be run.
pub fn description() -> Option<String> {
    // Left behind when the program ended before `read` could remove it.
    let _ = std::fs::remove_dir_all(own_prefix());
    let old = saved();
    let fresh = std::fs::metadata(file()).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < KEEP);
    if let Some(d) = old.as_ref().filter(|_| fresh) {
        return Some(d.description.clone());
    }
    match read().and_then(|d| login::write_private(&file(), &serde_json::to_vec(&d)?).map(|()| d)) {
        Ok(d) => Some(d.description),
        Err(e) => {
            login::note_launcher(&format!("device description: {e:#}"));
            old.map(|d| d.description)
        }
    }
}

/// A prefix for when there is no game yet: a few hundred MB, used once and removed.
fn own_prefix() -> PathBuf {
    login::state_dir().join("device-prefix")
}

fn read() -> Result<Device> {
    let games = Config::load(&config_path()).map(|c| c.games).unwrap_or_default();
    if let Some(game) = pick(games.values()) {
        return parse(&login::run_helper(game, &["device"], None)?);
    }
    login::private_state_dir()?;
    let dir = own_prefix();
    std::fs::create_dir_all(&dir)?;
    let out = login::run_helper(&Game { product: "wow".into(), prefix: Some(dir.clone()), ..Game::default() }, &["device"], None);
    std::thread::spawn(move || {
        // Wine keeps writing to it for a moment.
        for _ in 0..30 {
            std::thread::sleep(Duration::from_secs(1));
            if std::fs::remove_dir_all(&dir).is_ok() && !dir.exists() {
                return;
            }
        }
    });
    parse(&out?)
}

/// The game whose prefix has an id already, from the official client or a game, else any with a prefix.
fn pick<'a>(games: impl Iterator<Item = &'a Game> + Clone) -> Option<&'a Game> {
    let registry = |g: &Game| {
        let p = g.prefix.as_deref()?;
        [p.join("pfx/user.reg"), p.join("user.reg")].into_iter().find(|f| f.is_file())
    };
    games.clone().find(|g| registry(g).is_some_and(|f| has_identity(&f))).or_else(|| games.clone().find(|g| registry(g).is_some()))
}

fn has_identity(registry: &Path) -> bool {
    std::fs::read(registry).is_ok_and(|b| String::from_utf8_lossy(&b).contains(r"\\Battle.net\\Identity]"))
}

fn parse(out: &str) -> Result<Device> {
    let (identity, description) = out.split_once('\n').map(|(a, b)| (a.trim(), b.trim())).context("the helper could not read the device")?;
    let known = serde_json::from_str::<std::collections::BTreeMap<String, u32>>(description).is_ok_and(|m| m.len() == 23);
    if identity.len() != 128 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) || !known {
        bail!("the helper's device description has an unknown shape");
    }
    Ok(Device { identity: identity.into(), description: description.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helpers_answer_is_checked_before_it_is_sent() {
        let id = "0f".repeat(64);
        let fields = |n: u32| format!("{{ {} }}", (0..n).map(|i| format!("\"K{i}\" : {i}")).collect::<Vec<_>>().join(", "));
        let d = parse(&format!("{id}\r\n{}\r\n", fields(23))).unwrap();
        assert_eq!((d.identity.as_str(), d.description.as_str()), (id.as_str(), fields(23).as_str()), "spaces stay as the official client writes them");
        assert!(parse("failed").is_err());
        assert!(parse(&format!("{id}\n{}", fields(22))).is_err());
        assert!(parse(&format!("{}\n{}", &id[1..], fields(23))).is_err());
    }

    #[test]
    fn a_prefix_the_official_client_was_used_in_comes_first() {
        let d = tempfile::tempdir().unwrap();
        let game = |name: &str, registry: Option<&str>| {
            let prefix = d.path().join(name);
            std::fs::create_dir_all(prefix.join("pfx")).unwrap();
            if let Some(r) = registry {
                std::fs::write(prefix.join("pfx/user.reg"), r).unwrap();
            }
            Game { product: name.into(), prefix: Some(prefix), ..Game::default() }
        };
        let empty = game("empty", None);
        let plain = game("plain", Some("[Software\\\\Wine]\n"));
        let official = game("official", Some("[Software\\\\Blizzard Entertainment\\\\Battle.net\\\\Identity] 1790280605\n"));
        let none = Game::default();
        let name = |games: &[&Game]| pick(games.iter().copied()).map(|g| g.product.clone());
        assert_eq!(name(&[&none, &empty, &plain, &official]).as_deref(), Some("official"));
        assert_eq!(name(&[&none, &empty, &plain]).as_deref(), Some("plain"));
        assert_eq!(name(&[&none, &empty]), None);
    }
}
