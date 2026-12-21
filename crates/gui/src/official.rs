//! The pictures the official launcher shows for each game. They come from its product database, a small JSON tree on
//! Blizzard's CDN that names every file by its content hash; fetched once and kept in the cache directory.
use crate::icons::{RawIcon, to_color_image};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const CDN: &str = "https://us.cdn.blizzard.com/tpr/catalogs";
const VERSIONS: &str = "http://us.patch.battle.net:1119/catalogs/versions";
const MAX_FILE: usize = 16_000_000;
/// How long the newest database found is trusted before asking again.
const FRESH_SECS: u64 = 6 * 3600;

/// What to fetch for a game.
#[derive(Clone, Copy, Default)]
pub(crate) struct Want {
    /// The art behind the page's left column and the game's logo.
    pub page: bool,
    /// The poster on the library card.
    pub card: bool,
    /// The small vector icon.
    pub icon: bool,
}

#[derive(Default)]
pub(crate) struct Art {
    pub panel: Option<RawIcon>,
    pub logo: Option<RawIcon>,
    pub card: Option<RawIcon>,
    pub icon: Option<Vec<u8>>,
}

fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join("catalog"))
}

fn valid_hash(h: &str) -> bool {
    h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn get(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let r = client.get(url).send().await.ok()?.error_for_status().ok()?;
    if r.content_length().is_some_and(|n| n as usize > MAX_FILE) {
        return None;
    }
    let b = r.bytes().await.ok()?;
    (b.len() <= MAX_FILE).then(|| b.to_vec())
}

/// A file by content hash, from the cache or else the CDN.
async fn blob(client: &reqwest::Client, hash: &str) -> Option<Vec<u8>> {
    if !valid_hash(hash) {
        return None;
    }
    let file = dir()?.join(hash);
    if let Ok(b) = std::fs::read(&file) {
        return Some(b);
    }
    let b = get(client, &format!("{CDN}/data/{}/{}/{hash}", &hash[..2], &hash[2..4])).await?;
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = std::fs::write(&file, &b);
    Some(b)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The hash of the newest database's root file.
async fn root_hash(client: &reqwest::Client) -> Option<String> {
    let pointer = dir()?.join("root");
    let saved = std::fs::read_to_string(&pointer).ok().and_then(|s| {
        let (t, h) = s.trim().split_once(' ')?;
        Some((t.parse::<u64>().ok()?, h.to_string()))
    });
    if let Some((t, h)) = &saved
        && now().saturating_sub(*t) < FRESH_SECS
        && valid_hash(h)
    {
        return Some(h.clone());
    }
    let fresh = async {
        let versions = String::from_utf8(get(client, VERSIONS).await?).ok()?;
        // The rows are named PUB-<n>; the highest is the newest.
        let build = versions
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut c = l.split('|');
                let n: u32 = c.next()?.strip_prefix("PUB-")?.parse().ok()?;
                Some((n, c.next()?.to_string()))
            })
            .max()?
            .1;
        if !valid_hash(&build) {
            return None;
        }
        let config = String::from_utf8(get(client, &format!("{CDN}/config/{}/{}/{build}", &build[..2], &build[2..4])).await?).ok()?;
        config.lines().find_map(|l| l.strip_prefix("root = ")).map(|h| h.trim().to_string()).filter(|h| valid_hash(h))
    }
    .await;
    match fresh {
        Some(h) => {
            let _ = std::fs::create_dir_all(pointer.parent()?);
            let _ = std::fs::write(&pointer, format!("{} {h}", now()));
            Some(h)
        }
        None => saved.map(|(_, h)| h).filter(|h| valid_hash(h)),
    }
}

async fn json(client: &reqwest::Client, hash: &str) -> Option<Value> {
    serde_json::from_slice(&blob(client, hash).await?).ok()
}

/// The fragment (one game's part of the database) by name.
async fn fragment(client: &reqwest::Client, root: &Value, name: &str) -> Option<Value> {
    let hash = root["fragments"].as_array()?.iter().find(|f| f["name"] == name)?["hash"].as_str()?;
    json(client, hash).await
}

/// The CDN's name for a game's database fragment.
fn fragment_name(product: &str) -> Option<&'static str> {
    Some(match product {
        p if p.starts_with("wow") => "world_of_warcraft",
        "fenris" => "fenris",
        "d3" => "diablo_iii",
        "osi" => "osi",
        "w3" => "warcraft_iii",
        "w1r" => "warcraft_i_remastered",
        "s2" => "starcraft_ii",
        "s1" => "starcraft_remastered",
        "pro" => "overwatch",
        "hero" => "heroes",
        "hsb" => "hearthstone",
        "d1" => "diablo_i",
        "w2" => "warcraft_ii",
        "w2r" => "warcraft_ii_remastered",
        "drtl" => "diablo_i",
        "war1" => "warcraft_i",
        "w2bn" => "warcraft_ii",
        "anbs" => "anbs",
        "gryphon" => "gryphon",
        "auks" => "auks",
        "btlr" => "btlr",
        "nina" => "nina",
        "fore" => "fore",
        "odin" => "odin",
        "lazr" => "lazarus",
        "aqua" => "aqua",
        "aris" => "aris",
        "ark" => "arkansas",
        "malb" => "malb",
        "lyra" => "lyra",
        "lbra" => "libra",
        "wlby" => "wlby",
        _ => return None,
    })
}

/// The file names for a game's page art, logo, poster and icon.
struct Keys {
    panel: Option<String>,
    logo: Option<String>,
    card: Option<String>,
    icon: Option<String>,
}

/// Every WoW version has its own art in the one fragment.
fn wow_keys(product: &str) -> Keys {
    let k = |s: &str| Some(format!("world_of_warcraft#{s}"));
    match product {
        "wowf" => Keys { panel: k("WOW_BACKGROUND_FOREVER"), logo: k("WOW_FOREVER_LOGO"), card: k("WOW_FOREVER_KEY_ART"), icon: k("WOW_FOREVER_ICON_SVG") },
        "wow_classic" | "wow_classic_ptr" | "wow_classic_beta" => {
            Keys { panel: k("WOW_BACKGROUND_CLASSIC_MOP"), logo: k("WOW_CLASSIC_MOP_LOGO"), card: k("WOW_CLASSIC_MOP_KEY_ART"), icon: k("WOW_CLASSIC_MOP_ICON_SVG") }
        }
        "wow_anniversary" => Keys { panel: k("WOW_BACKGROUND_CLASSIC_BC_ANNIVERSARY"), logo: k("WOW_CLASSIC_BC_ANNIVERSARY_LOGO"), card: None, icon: k("WOW_HUB_PLAY_SELECTOR_ICON_CLASSIC_BC_ANNIVERSARY") },
        "wow_classic_era" | "wow_classic_era_ptr" => Keys { panel: k("WOW_BACKGROUND_CLASSIC_ERA_BASE"), logo: k("WOW_CLASSIC_LOGO"), card: None, icon: k("WOW_HUB_PLAY_SELECTOR_ICON_CLASSIC_ERA_BASE") },
        _ => Keys { panel: k("WOW_BACKGROUND_MIDNIGHT"), logo: k("WOW_LOGO_MIDNIGHT"), card: k("WOW_KEY_ART_MIDNIGHT"), icon: k("WOW_ICON_SVG") },
    }
}

/// Any other game names its files in the first product of its fragment.
fn plain_keys(frag: &Value) -> Keys {
    let base = frag["products"].as_array().and_then(|p| p.iter().find(|p| p["base"]["logo"].is_string())).map(|p| &p["base"]);
    let get = |k: &str| base.and_then(|b| b[k].as_str()).map(str::to_string);
    Keys { panel: get("background"), logo: get("logo"), card: get("key_art"), icon: get("icon_svg") }
}

fn file_hash<'a>(frag: &'a Value, key: &Option<String>) -> Option<&'a str> {
    frag["files"]["default"][key.as_deref()?]["hash"].as_str()
}

fn decode(bytes: &[u8], max: u32) -> Option<RawIcon> {
    let img = image::load_from_memory(bytes).ok()?;
    Some(to_color_image(&img).fit(max))
}

/// What the official launcher has for `product`; whatever is missing or unreachable stays empty.
pub(crate) async fn fetch(client: &reqwest::Client, product: &str, want: Want) -> Art {
    let mut art = Art::default();
    let Some(name) = fragment_name(product) else { return art };
    let Some(root) = json(client, &root_hash(client).await.unwrap_or_default()).await else { return art };
    let Some(frag) = fragment(client, &root, name).await else { return art };
    let keys = if name == "world_of_warcraft" { wow_keys(product) } else { plain_keys(&frag) };
    if want.page {
        if let Some(h) = file_hash(&frag, &keys.panel) {
            art.panel = blob(client, h).await.and_then(|b| decode(&b, 900));
        }
        if let Some(h) = file_hash(&frag, &keys.logo) {
            art.logo = blob(client, h).await.and_then(|b| decode(&b, 560));
        }
    }
    if want.card
        && let Some(h) = file_hash(&frag, &keys.card)
    {
        art.card = blob(client, h).await.and_then(|b| decode(&b, 480));
    }
    if want.icon
        && let Some(h) = file_hash(&frag, &keys.icon)
    {
        art.icon = blob(client, h).await.filter(|b| b.starts_with(b"<") || b.starts_with(b"\xef\xbb\xbf<"));
    }
    art
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wow_version_has_its_own_panel_and_logo() {
        let panel = |p: &str| wow_keys(p).panel;
        assert_ne!(panel("wow"), panel("wowf"));
        assert_ne!(panel("wowf"), panel("wow_classic"));
        assert_ne!(panel("wow_classic"), panel("wow_classic_era"));
        assert_eq!(panel("wow"), panel("wowt"));
        assert_eq!(fragment_name("wowf"), Some("world_of_warcraft"));
        assert_eq!(fragment_name("nope"), None);
    }

    #[test]
    fn plain_games_read_their_files_from_the_first_product_with_a_logo() {
        let frag: Value = serde_json::json!({
            "files": {"default": {"d3#D3_LOGO": {"hash": "00112233445566778899aabbccddeeff"}}},
            "products": [{"base": {}}, {"base": {"logo": "d3#D3_LOGO", "key_art": "d3#D3_KEY_ART"}}]
        });
        let keys = plain_keys(&frag);
        assert_eq!(file_hash(&frag, &keys.logo), Some("00112233445566778899aabbccddeeff"));
        // A name the database does not list gives nothing, not a wrong file.
        assert_eq!(file_hash(&frag, &keys.card), None);
    }
}
