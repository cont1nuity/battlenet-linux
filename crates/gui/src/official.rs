//! The pictures the official launcher shows for each game. They come from its product database, a small JSON tree on
//! Blizzard's CDN that names every file by its content hash; fetched once and kept in the cache directory.
use crate::icons::{RawIcon, to_color_image};
use bnet_core::bgs::program_code;
use bnet_core::social::Possessions;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CDN: &str = "https://us.cdn.blizzard.com/tpr/catalogs";
const VERSIONS: &str = "https://us.version.battle.net/v2/products/catalogs/versions";
const MAX_FILE: usize = 16_000_000;
/// How long the newest database found is trusted before asking again.
const FRESH_SECS: u64 = 6 * 3600;

/// How long offers are good for: an hour, as the saved database may be about to run out, or until the network may be back
/// when not all of them came from the newest one.
pub(crate) fn good_for(newest: bool) -> Duration {
    Duration::from_secs(if newest { 3600 } else { 300 })
}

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
    /// Who gets the game and its versions.
    pub offer: bool,
}

#[derive(Default)]
pub(crate) struct Art {
    pub panel: Option<RawIcon>,
    pub logo: Option<RawIcon>,
    pub card: Option<RawIcon>,
    pub icon: Option<Vec<u8>>,
    pub upgrade: Option<Upgrade>,
    pub offer: Option<Offer>,
    /// The offer is missing or from an old database, since the newest one could not be had.
    pub offer_failed: bool,
}

/// Which accounts have a game (see `owned`), and which of its versions can be played (see `unavailable`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Offer {
    rules: Value,
    /// The game's products, and whether Blizzard has ended them.
    ended: HashMap<String, bool>,
    /// The product type the rules know a version by.
    kinds: HashMap<String, String>,
}

pub(crate) fn offer_of(frag: &Value) -> Option<Offer> {
    let rules = frag.get("program_configuration")?.clone();
    let types: Vec<_> = frag["products"].as_array().into_iter().flatten().filter_map(|p| p["base"]["types"].as_object()).flatten().collect();
    let (mut ended, mut kinds) = (HashMap::new(), HashMap::new());
    for (uid, install) in frag["installs"].as_object().into_iter().flatten() {
        let product = install["tact_product"].as_str().unwrap_or(uid);
        ended.insert(product.to_string(), install["deprecated"] == true);
        if let Some((kind, _)) = types.iter().find(|(_, t)| t["uid"] == uid.as_str()) {
            kinds.insert(product.to_string(), kind.to_string());
        }
    }
    Some(Offer { rules, ended, kinds })
}

impl Offer {
    /// Whether `product` is one of this game's, such as a beta the launcher does not know.
    pub(crate) fn lists(&self, product: &str) -> bool {
        self.ended.contains_key(product)
    }
}

/// Whether `product` cannot be played: Blizzard has ended it, or no rule gives this test version of WoW to an account that
/// has `have`. None when that takes knowing the account.
pub(crate) fn unavailable(product: &str, offer: &Offer, have: Option<&Possessions>, region: &str) -> Option<bool> {
    if offer.ended.get(product) == Some(&true) {
        return Some(true);
    }
    // A live game keeps Play whatever the rules say: they tell what to show, and a login for another account may be saved.
    let Some(kind) = offer.kinds.get(product).filter(|_| product.starts_with("wow") && bnet_core::catalog::is_test_realm(product)) else { return Some(false) };
    let have = have?;
    Some(offer.rules.as_object().is_some_and(|programs| !programs.values().any(|p| adds_game(p, kind, have, region))))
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

/// Whether an account that has `have` gets `product`, by the rules of the game's programs.
pub(crate) fn owned(product: &str, offer: &Offer, have: &Possessions, region: &str) -> bool {
    // This one shares the rules of Warcraft III: Reforged.
    let version = if product == "w3-legacy-tft" { "legacy" } else { "retail" };
    offer.rules.as_object().is_none_or(|programs| programs.values().any(|p| adds_game(p, version, have, region)))
}

/// Whether one of the rules in `v` that apply, or one inside it, adds this version of a game.
fn adds_game(v: &Value, version: &str, have: &Possessions, region: &str) -> bool {
    ["run_each_rule", "run_first_rule"].iter().filter_map(|k| v[k].as_array()).flatten().any(|rule| {
        // What is not known here counts as met: better a game too many than one missing.
        applies(&rule["match"], have, region) != Some(false)
            && rule["actions"].as_array().is_some_and(|acts| acts.iter().any(|a| a["add_product"]["product_id"]["type"] == version || adds_game(a, version, have, region)))
    })
}

/// Whether a rule's condition holds; none when that is not known here.
fn applies(condition: &Value, have: &Possessions, region: &str) -> Option<bool> {
    let Value::Object(parts) = condition else { return Some(*condition != false) };
    // Whether one of them is `wanted`.
    let any = |results: Vec<Option<bool>>, wanted: bool| {
        if results.contains(&Some(wanted)) { Some(true) } else if results.contains(&None) { None } else { Some(false) }
    };
    let here = |r: &Value| r.as_str().is_some_and(|r| r.eq_ignore_ascii_case(region));
    let results = parts.iter().map(|(kind, v)| {
        let each = || v.as_array().into_iter().flatten().map(|c| applies(c, have, region)).collect();
        match kind.as_str() {
            "any_of" => any(each(), true),
            "all_of" => any(each(), false).map(|b| !b),
            "none_of" => any(each(), true).map(|b| !b),
            "not" => applies(v, have, region).map(|b| !b),
            "license_id" => {
                let mut ids = Vec::new();
                licenses_in(condition, &mut ids);
                Some(ids.iter().any(|id| have.licenses.contains(id)))
            }
            // One in another region is not known here.
            "game_account" => v["program_id"].as_str().and_then(|p| match &v["region"] {
                _ if !have.programs.contains(&program_code(p)) => Some(false),
                Value::Null => Some(true),
                Value::Array(regions) => regions.iter().any(here).then_some(true),
                one => here(one).then_some(true),
            }),
            "account_region" => v.as_array().map(|r| r.iter().any(here)),
            // An internet café.
            "igr" => Some(*v == false),
            _ => None,
        }
    });
    any(results.collect(), false).map(|b| !b)
}

fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join("catalog"))
}

fn valid_hash(h: &str) -> bool {
    h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

/// For what the launcher fetches from Blizzard on its own: under the name of the official app or of its browser.
pub(crate) fn client(user_agent: &str) -> reqwest::Client {
    reqwest::Client::builder().user_agent(user_agent).timeout(std::time::Duration::from_secs(30)).build().unwrap_or_default()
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
    // Whole or not at all: what is there is never fetched again.
    let part = file.with_extension("part");
    let _ = std::fs::write(&part, &b).and_then(|()| std::fs::rename(&part, &file));
    Some(b)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The hash of the newest database's root file, or of the last one known when that cannot be asked for, and whether it is
/// the newest.
async fn root_hash(client: &reqwest::Client) -> Option<(String, bool)> {
    let pointer = dir()?.join("root");
    let saved = std::fs::read_to_string(&pointer).ok().and_then(|s| {
        let (t, h) = s.trim().split_once(' ')?;
        Some((t.parse::<u64>().ok()?, h.to_string()))
    });
    if let Some((t, h)) = &saved
        && now().abs_diff(*t) < FRESH_SECS
        && valid_hash(h)
    {
        return Some((h.clone(), true));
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
            Some((h, true))
        }
        None => saved.map(|(_, h)| (h, false)).filter(|(h, _)| valid_hash(h)),
    }
}

async fn json(client: &reqwest::Client, hash: &str) -> Option<Value> {
    let parsed = serde_json::from_slice(&blob(client, hash).await?).ok();
    if parsed.is_none() {
        // Half written by a version before this one, or the disk was full.
        let _ = std::fs::remove_file(dir()?.join(hash));
    }
    parsed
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

/// Every WoW version has its own art in the one fragment, which also says what a beta is of at the moment.
fn wow_keys(frag: &Value, product: &str) -> Keys {
    let products = || frag["products"].as_array().into_iter().flatten();
    let wow = products().find(|p| p["id"] == "WoW").map_or(&Value::Null, |p| &p["base"]);
    // The live game's entry has no id of its own.
    let uid = bnet_core::catalog::launch_uid(product);
    let types = || wow["types"].as_object().into_iter().flatten();
    let (kind, version) = types().find(|(_, t)| t["uid"] == uid).map_or(("retail", &wow["types"]["retail"]), |(k, t)| (k.as_str(), t));
    let tab = products().map(|p| &p["base"]).find(|b| b["default_product_type"] == kind).unwrap_or(&Value::Null);
    let first = |of: &[&Value]| of.iter().find_map(|v| v.as_str()).map(str::to_string);
    Keys {
        panel: first(&[&version["background"], &wow["background"]]),
        logo: first(&[&version["logo"], &wow["logo"]]),
        card: first(&[&wow["key_art"]]),
        icon: first(&[&tab["icon_svg"], &version["play_selector_icon"], &wow["icon_svg"]]),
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
    art.offer_failed = want.offer;
    let Some((hash, newest)) = root_hash(client).await else { return art };
    let Some(root) = json(client, &hash).await else { return art };
    let Some(frag) = fragment(client, &root, name).await else { return art };
    let keys = if name == "world_of_warcraft" { wow_keys(&frag, product) } else { plain_keys(&frag) };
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
    if want.offer {
        art.offer = offer_of(&frag);
        art.offer_failed = !newest || art.offer.is_none();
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
    fn a_game_is_owned_when_a_rule_that_adds_it_applies() {
        let have = Possessions { licenses: [92204, 615331].into(), programs: [program_code("Pro")].into() };
        let owned = |condition: Value, kind: &str| {
            let add = serde_json::json!({"add_product": {"product_id": {"id": "X", "type": kind}}});
            // As in the database: the rule itself, and the same one level down.
            let flat = serde_json::json!({"X": {"run_each_rule": [{"match": condition.clone(), "actions": [{"add_tag": "x"}, add.clone()]}]}});
            let deep = serde_json::json!({"X": {"run_each_rule": [{"actions": [{"run_first_rule": [{"match": condition, "actions": [add]}]}]}]}});
            let offer = |rules: Value| super::offer_of(&serde_json::json!({"program_configuration": rules})).unwrap();
            let r = super::owned("pro", &offer(flat), &have, "eu");
            assert_eq!(super::owned("pro", &offer(deep), &have, "eu"), r);
            r
        };
        let json = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        for (condition, yes) in [
            ("null", true),
            ("true", true),
            (r#"{"license_id": 92204}"#, true),
            (r#"{"license_id": [1, 92204]}"#, true),
            (r#"{"license_id": [1, 2]}"#, false),
            (r#"{"game_account": {"program_id": "Pro"}}"#, true),
            (r#"{"game_account": {"program_id": "AUKS"}}"#, false),
            (r#"{"any_of": [{"license_id": 1}, {"igr": true}]}"#, false),
            (r#"{"all_of": [{"any_of": [{"license_id": 615331}, {"igr": true}]}, {"not": {"account_region": ["CN"]}}]}"#, true),
            (r#"{"all_of": [{"account_region": ["CN"]}, {"not": {"license_id": 1}}]}"#, false),
            (r#"{"all_of": [{"license_id": [92204]}, {"none_of": [{"license_id": [615331, 2]}]}]}"#, false),
            (r#"{"something_new": 1}"#, true),
            (r#"{"not": {"something_new": 1}}"#, true),
            (r#"{"none_of": [{"something_new": 1}]}"#, true),
            (r#"{"none_of": [{"something_new": 1}, {"license_id": 92204}]}"#, false),
            (r#"{"all_of": [{"something_new": 1}, {"license_id": 1}]}"#, false),
            (r#"{"account_region": "CN"}"#, true),
            (r#"{"game_account": {"program_id": "Pro", "region": ["US", "EU"]}}"#, true),
            (r#"{"not": {"game_account": {"program_id": "Pro", "region": "EU"}}}"#, false),
            (r#"{"not": {"game_account": {"program_id": "Pro", "region": ["CN"]}}}"#, true),
            (r#"{"game_account": {"program_id": "Pro", "region": ["CN"]}}"#, true),
            (r#"{"game_account": {"program_id": "AUKS", "region": ["EU"]}}"#, false),
        ] {
            assert_eq!(owned(json(condition), "retail"), yes, "{condition}");
        }
        assert!(!owned(Value::Null, "ptr"), "a test version alone is not the game");
        // Warcraft III has both versions in one set of rules.
        let rule = |license: u32, kind: &str| serde_json::json!({"match": {"license_id": license}, "actions": [{"add_product": {"product_id": {"type": kind}}}]});
        let both = super::offer_of(&serde_json::json!({"program_configuration": {"W3": {"run_each_rule": [rule(1, "retail"), rule(92204, "legacy")]}}})).unwrap();
        assert_eq!(["w3", "w3-legacy-tft"].map(|p| super::owned(p, &both, &have, "eu")), [false, true]);
    }

    #[test]
    fn a_version_is_unavailable_when_it_ended_or_the_account_does_not_get_it() {
        let rule = |license: u32, kind: &str| serde_json::json!({"match": {"license_id": license}, "actions": [{"add_product": {"product_id": {"type": kind}}}]});
        let offer = super::offer_of(&serde_json::json!({
            "installs": {
                "wow": {"tact_product": "wow"}, "wow_beta": {"tact_product": "wow_beta", "deprecated": true},
                "wow_ptr": {"tact_product": "wowt"}, "wow_ptr_x": {"tact_product": "wowxptr"}, "wow_classic": {"tact_product": "wow_classic"},
            },
            "products": [{"base": {"types": {"retail": {}, "beta": {"uid": "wow_beta"}, "ptr": {"uid": "wow_ptr"}, "wow_ptr_x": {"uid": "wow_ptr_x"}, "wow_classic": {"uid": "wow_classic"}}}}],
            "program_configuration": {"WoW": {"run_each_rule": [rule(1, "beta"), rule(1, "ptr"), rule(2, "wow_ptr_x"), rule(2, "wow_classic")]}},
        }))
        .unwrap();
        let have = Possessions { licenses: [1].into(), ..Default::default() };
        let all = |have| ["wow_beta", "wowt", "wowxptr", "wow_classic", "wow", "wow_classic_ptr"].map(|p| super::unavailable(p, &offer, have, "eu"));
        // A live version keeps Play, and so does one the database says nothing about.
        assert_eq!(all(Some(&have)), [true, false, true, false, false, false].map(Some));
        assert_eq!(all(None), [Some(true), None, None, Some(false), Some(false), Some(false)]);

        // The Beta's own rule, for when Blizzard opens it again: a WoW account outside China with one of the licenses.
        let beta = super::offer_of(&serde_json::json!({
            "installs": {"wow_beta": {"tact_product": "wow_beta"}},
            "products": [{"base": {"types": {"beta": {"uid": "wow_beta"}}}}],
            "program_configuration": {"WoW": {"run_each_rule": [{
                "actions": [{"add_product": {"level": "program", "product_id": {"id": "WoWX12", "type": "beta"}}}],
                "match": {"all_of": [{"not": {"game_account": {"program_id": "WoW", "region": ["CN"]}}}, {"license_id": [1126660, 1106074]}]}}]}},
        }))
        .unwrap();
        let blocked = |license: u64, region: &str| {
            let have = Possessions { licenses: [license].into(), programs: [program_code("WoW")].into() };
            super::unavailable("wow_beta", &beta, Some(&have), region).unwrap()
        };
        assert_eq!([blocked(1126660, "eu"), blocked(1, "eu"), blocked(1126660, "cn")], [false, true, true]);
    }

    #[test]
    fn a_wow_version_has_the_art_the_database_names_for_it() {
        let frag = |beta: &str| {
            serde_json::json!({"products": [
                {"id": "WoWF", "base": {"default_product_type": "wowf", "icon_svg": "FOREVER_ICON"}},
                {"id": "WoW", "base": {"default_product_type": "retail", "background": "OLD", "logo": "LOGO", "icon_svg": "ICON", "key_art": "ART", "types": {
                    "retail": {"background": "MIDNIGHT", "play_selector_icon": "HUB_ICON"},
                    "ptr": {"uid": "wow_ptr", "background": "MIDNIGHT"},
                    "wowf": {"uid": "wowf", "background": "FOREVER", "logo": "FOREVER_LOGO", "play_selector_icon": "HUB_FOREVER"},
                    "wow_anniversary": {"uid": "wow_classic_anniversary", "background": "ANNIVERSARY", "logo": "CLASSIC_LOGO"},
                    "wow_classic_beta": {"uid": "wow_classic_beta", "background": beta, "logo": format!("{beta}_LOGO"), "play_selector_icon": format!("HUB_{beta}")},
                }}},
            ]})
        };
        let keys = |beta, product| {
            let k = wow_keys(&frag(beta), product);
            [k.panel, k.logo, k.icon, k.card].map(Option::unwrap_or_default)
        };
        assert_eq!(keys("FOREVER", "wow"), ["MIDNIGHT", "LOGO", "ICON", "ART"]);
        assert_eq!(keys("FOREVER", "wowt"), ["MIDNIGHT", "LOGO", "ICON", "ART"]);
        assert_eq!(keys("FOREVER", "wowf"), ["FOREVER", "FOREVER_LOGO", "FOREVER_ICON", "ART"]);
        // The beta is of whatever Blizzard tests at the moment.
        assert_eq!(keys("FOREVER", "wow_classic_beta")[..3], ["FOREVER", "FOREVER_LOGO", "HUB_FOREVER"]);
        assert_eq!(keys("MOP", "wow_classic_beta")[..3], ["MOP", "MOP_LOGO", "HUB_MOP"]);
        assert_eq!(keys("MOP", "wow_anniversary")[..2], ["ANNIVERSARY", "CLASSIC_LOGO"], "found by the name the database has for it");
        assert_eq!(wow_keys(&serde_json::json!({}), "wow").logo, None, "a database without it");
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
