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
    /// Whether the game has an expansion to buy, and which licenses mean it is owned.
    pub upgrade: bool,
}

#[derive(Default)]
pub(crate) struct Art {
    pub panel: Option<RawIcon>,
    pub logo: Option<RawIcon>,
    pub card: Option<RawIcon>,
    pub icon: Option<Vec<u8>>,
    pub upgrade: Option<Upgrade>,
}

/// What the official launcher offers a game account that lacks the newest expansion: where it is sold, and the licenses
/// that mean the account has it (then there is no upgrade to offer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Upgrade {
    /// The product's name in the shop's address.
    pub slug: String,
    pub owned: Vec<u64>,
}

/// The product type the database knows a WoW version by, where an upgrade is offered.
fn upgrade_type(product: &str) -> Option<&'static str> {
    match product {
        "wow" => Some("retail"),
        "wowf" => Some("wowf"),
        _ => None,
    }
}

/// The upgrade link of a version, and the licenses that hide it. The database says it in two places: the version's quick
/// links hold the link, and a variant of the product that hides it is added by a rule that matches the licenses of an
/// account that has the expansion.
fn upgrade_of(frag: &Value, db_type: &str) -> Option<Upgrade> {
    let product = frag["products"].as_array()?.iter().find(|p| p["id"] == "WoW")?;
    let link = product["base"]["types"][db_type]["quick_links"].as_array()?.iter().find(|l| l["id"] == "upgrade" && l["hidden"] != true)?;
    let slug = link["action"]["url"].as_str()?.split_once("/shop/product/")?.1.trim_matches('/').to_string();
    let hiding: Vec<&str> = product["variants"]
        .as_object()?
        .iter()
        .filter(|(_, v)| v["types"][db_type]["quick_links"].as_array().is_some_and(|l| l.iter().any(|q| q["id"] == "upgrade" && q["hidden"] == true)))
        .map(|(k, _)| k.as_str())
        .collect();
    let mut owned = Vec::new();
    licenses_of_rules(&frag["program_configuration"]["WoW"]["run_each_rule"], &hiding, db_type, &mut owned);
    owned.sort_unstable();
    owned.dedup();
    (!slug.is_empty() && !owned.is_empty()).then_some(Upgrade { slug, owned })
}

/// The licenses in the match of every rule that adds one of the `hiding` variants for `db_type`.
fn licenses_of_rules(v: &Value, hiding: &[&str], db_type: &str, out: &mut Vec<u64>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| licenses_of_rules(x, hiding, db_type, out)),
        Value::Object(o) => {
            let adds = o.get("actions").and_then(Value::as_array).is_some_and(|acts| {
                acts.iter().any(|a| {
                    let id = &a["add_product"]["product_id"];
                    id["type"] == db_type && id["id"].as_str().is_some_and(|i| hiding.contains(&i))
                })
            });
            if let (true, Some(m)) = (adds, o.get("match")) {
                licenses_in(m, out);
            }
            o.values().for_each(|x| licenses_of_rules(x, hiding, db_type, out));
        }
        _ => {}
    }
}

/// Every number under a `license_id` in a rule's condition.
fn licenses_in(v: &Value, out: &mut Vec<u64>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| licenses_in(x, out)),
        Value::Object(o) => {
            for (k, x) in o {
                if k == "license_id" {
                    match x {
                        Value::Array(a) => out.extend(a.iter().filter_map(Value::as_u64)),
                        n => out.extend(n.as_u64()),
                    }
                } else {
                    licenses_in(x, out);
                }
            }
        }
        _ => {}
    }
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
        "w3" | "w3-legacy-tft" => "warcraft_iii",
        "w1r" => "warcraft_i_remastered",
        "s2" => "starcraft_ii",
        "s1" => "starcraft_remastered",
        "pro" => "overwatch",
        "hero" => "heroes",
        "hsb" => "hearthstone",
        "d1" => "diablo_i",
        "w2" => "warcraft_ii",
        "w2r" => "warcraft_ii_remastered",
        "drtl" | "drtl2" => "diablo_i",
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
        "rtro" => "rtro",
        "pinta" => "pinta",
        "zeus" => "zeus",
        "viper" => "viper",
        "scor" => "scorpio",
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
    if want.upgrade {
        art.upgrade = upgrade_type(product).and_then(|t| upgrade_of(&frag, t));
    }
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
    fn an_upgrade_is_the_base_link_unless_a_license_adds_the_variant_that_hides_it() {
        let frag: Value = serde_json::json!({
            "products": [{"id": "WoW",
                "base": {"types": {
                    "retail": {"quick_links": [{"id": "patch_notes"}, {"id": "upgrade", "action": {"type": "upgrade", "url": "nydus://client/shop/product/world-of-warcraft-midnight"}}]},
                    "wowf": {"quick_links": [{"id": "upgrade", "action": {"type": "url", "url": "nydus://client/shop/product/world-of-warcraft-forever"}}]},
                    "wow_classic": {"quick_links": []}}},
                "variants": {
                    "WoWX12": {"types": {"retail": {"quick_links": [{"id": "upgrade", "hidden": true}]}}},
                    "WoWFNoUpgrade": {"types": {"wowf": {"quick_links": [{"id": "upgrade", "hidden": true}]}}},
                    "WoWPTR": {"supported_regions": ["XX"]}}}],
            "program_configuration": {"WoW": {"run_each_rule": [
                {"match": {"game_account": {"program_id": "WoW"}}, "actions": [{"run_first_rule": [
                    {"match": {"license_id": [1106089]}, "actions": [{"add_product": {"product_id": {"id": "WoWX12", "type": "retail"}}}]},
                    {"actions": [{"add_product": {"product_id": {"id": "WoW", "type": "retail"}}}]}]}]},
                {"actions": [{"run_first_rule": [
                    {"match": {"any_of": [{"all_of": [{"game_account": {"region": ["EU"]}}, {"license_id": [1209987]}]}, {"all_of": [{"license_id": [1177708]}]}]},
                     "actions": [{"add_product": {"product_id": {"id": "WoWFNoUpgrade", "type": "wowf"}}}]}]}]}]}}
        });
        assert_eq!(upgrade_of(&frag, "retail"), Some(Upgrade { slug: "world-of-warcraft-midnight".into(), owned: vec![1106089] }));
        assert_eq!(upgrade_of(&frag, "wowf"), Some(Upgrade { slug: "world-of-warcraft-forever".into(), owned: vec![1177708, 1209987] }));
        assert_eq!(upgrade_of(&frag, "wow_classic"), None, "a version with no upgrade link has none");
        assert_eq!((upgrade_type("wow"), upgrade_type("wowf"), upgrade_type("wow_classic")), (Some("retail"), Some("wowf"), None));
    }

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
