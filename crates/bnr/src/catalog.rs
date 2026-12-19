//! Games the launcher can install, with the key each uses for its saved login (the program code).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub product: &'static str,
    pub name: &'static str,
    /// Registry key under `Launch Options` that holds the game's login.
    pub program: &'static str,
}

pub const CATALOG: &[Entry] = &[
    Entry { product: "wow", name: "World of Warcraft", program: "WoW" },
    Entry { product: "wow_classic", name: "World of Warcraft Classic", program: "WoW" },
    Entry { product: "fenris", name: "Diablo IV", program: "Fen" },
    Entry { product: "d3", name: "Diablo III", program: "D3" },
    Entry { product: "osi", name: "Diablo II: Resurrected", program: "OSI" },
    Entry { product: "w3", name: "Warcraft III: Reforged", program: "W3" },
    Entry { product: "w1r", name: "Warcraft: Orcs & Humans Remastered", program: "W1" },
    Entry { product: "s2", name: "StarCraft II", program: "S2" },
    Entry { product: "s1", name: "StarCraft: Remastered", program: "S1" },
    Entry { product: "pro", name: "Overwatch", program: "Pro" },
    Entry { product: "hero", name: "Heroes of the Storm", program: "Hero" },
    Entry { product: "hsb", name: "Hearthstone", program: "WTCG" },
];

pub fn find(product: &str) -> Option<&'static Entry> {
    CATALOG.iter().find(|e| e.product == product)
}

/// Regions a game can be played in: code, name.
pub const REGIONS: &[(&str, &str)] = &[("us", "Americas (US)"), ("eu", "Europe (EU)"), ("kr", "Korea (KR)"), ("tw", "Taiwan (TW)"), ("cn", "China (CN)")];

/// Where a product sits in a list: WoW versions in the order the official client shows them, then the rest as listed.
pub fn product_order(product: &str) -> usize {
    const WOW: [&str; 9] = ["wow", "wow_classic", "wow_classic_era", "wowf", "wowt", "wowxptr", "wow_beta", "wow_classic_ptr", "wow_classic_beta"];
    WOW.iter().position(|p| *p == product).or_else(|| CATALOG.iter().position(|e| e.product == product).map(|i| 100 + i)).unwrap_or(1000)
}

/// The game a product belongs to: every WoW version is one game, any other product is its own.
pub fn family_id(product: &str) -> &str {
    if product.starts_with("wow") { "wow" } else { product }
}

pub fn family_name(id: &str) -> &str {
    if id == "wow" { "World of Warcraft" } else { display_name(id) }
}

/// Every game the launcher knows, WoW first.
pub fn families() -> Vec<&'static str> {
    CATALOG.iter().map(|e| family_id(e.product)).fold(Vec::new(), |mut v, f| {
        if !v.contains(&f) {
            v.push(f);
        }
        v
    })
}

/// A readable name for any product, falling back to the product id.
pub fn display_name(product: &str) -> &str {
    find(product).map_or(product, |e| e.name)
}

/// The name a game is listed under. WoW flavors are named for what they play, which follows the installed version.
pub fn game_title(product: &str, version: Option<&str>) -> String {
    let major = version.and_then(|v| v.split('.').next()).and_then(|m| m.parse::<u32>().ok());
    let retail = match major.unwrap_or(12) {
        12 => "Midnight",
        11 => "The War Within",
        10 => "Dragonflight",
        9 => "Shadowlands",
        8 => "Battle for Azeroth",
        7 => "Legion",
        6 => "Warlords of Draenor",
        5 => "Mists of Pandaria",
        4 => "Cataclysm",
        3 => "Wrath of the Lich King",
        2 => "The Burning Crusade",
        _ => "Retail",
    };
    let classic = match major.unwrap_or(5) {
        5 => "MOP Classic",
        4 => "Cata Classic",
        3 => "Wrath Classic",
        2 => "TBC Classic",
        _ => "Classic",
    };
    let flavor = match product {
        "wow" => retail,
        "wow_classic" => classic,
        "wow_classic_era" => "Classic Era",
        "wowf" => "Forever",
        "wowt" => "PTR",
        "wowxptr" => "Test",
        "wow_beta" => "Beta",
        "wow_classic_ptr" => "Classic PTR",
        "wow_classic_beta" => "Classic Beta",
        other => return display_name(other).to_string(),
    };
    format!("WoW: {flavor}")
}

/// Lowercase words joined by dashes, for a game's name in the config.
pub fn slug(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_names() {
        assert_eq!(slug("Diablo II: Resurrected"), "diablo-ii-resurrected");
        assert_eq!(display_name("fenris"), "Diablo IV");
        assert_eq!(display_name("nope"), "nope");
        assert_eq!(game_title("wow", Some("12.1.7.71586")), "WoW: Midnight");
        assert_eq!(game_title("wow", Some("11.2.0.1")), "WoW: The War Within");
        assert_eq!(game_title("wowf", Some("1.60.1.71542")), "WoW: Forever");
        assert_eq!(game_title("wow_classic", Some("5.5.1.1")), "WoW: MOP Classic");
        assert_eq!(game_title("wow_classic_era", None), "WoW: Classic Era");
        assert_eq!(game_title("fenris", None), "Diablo IV");
        assert_eq!((family_id("wow_classic_era"), family_id("fenris"), family_name("wow")), ("wow", "fenris", "World of Warcraft"));
        assert_eq!(families()[..2], ["wow", "fenris"]);
        assert_eq!(families().len(), CATALOG.len() - 1);
        let mut ids: Vec<_> = CATALOG.iter().map(|e| e.product).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
    }
}
