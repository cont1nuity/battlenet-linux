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
    Entry { product: "wow_classic_era", name: "World of Warcraft Classic Era", program: "WoW" },
    Entry { product: "wow_anniversary", name: "World of Warcraft Classic Anniversary", program: "WoW" },
    Entry { product: "wowf", name: "World of Warcraft: Forever", program: "WoW" },
    Entry { product: "wowt", name: "World of Warcraft PTR", program: "WoW" },
    Entry { product: "wowxptr", name: "World of Warcraft XPTR", program: "WoW" },
    Entry { product: "wow_beta", name: "World of Warcraft Beta", program: "WoW" },
    Entry { product: "wow_classic_ptr", name: "World of Warcraft Classic PTR", program: "WoW" },
    Entry { product: "wow_classic_era_ptr", name: "World of Warcraft Classic Era PTR", program: "WoW" },
    Entry { product: "fenris", name: "Diablo IV", program: "Fen" },
    Entry { product: "d3", name: "Diablo III", program: "D3" },
    Entry { product: "osi", name: "Diablo II: Resurrected", program: "OSI" },
    Entry { product: "anbs", name: "Diablo Immortal", program: "ANBS" },
    Entry { product: "drtl", name: "Diablo", program: "DRTL" },
    Entry { product: "drtl2", name: "Diablo: Hellfire", program: "DRTL" },
    Entry { product: "w3", name: "Warcraft III: Reforged", program: "W3" },
    Entry { product: "w3-legacy-tft", name: "Warcraft III (Legacy)", program: "W3" },
    Entry { product: "w1r", name: "Warcraft: Orcs & Humans Remastered", program: "W1R" },
    Entry { product: "war1", name: "Warcraft: Orcs & Humans", program: "W1" },
    Entry { product: "w2r", name: "Warcraft II Remastered", program: "W2R" },
    Entry { product: "w2bn", name: "Warcraft II: Battle.net Edition", program: "W2" },
    Entry { product: "gryphon", name: "Warcraft Rumble", program: "GRY" },
    Entry { product: "s2", name: "StarCraft II", program: "S2" },
    Entry { product: "s1", name: "StarCraft: Remastered", program: "S1" },
    Entry { product: "pro", name: "Overwatch", program: "Pro" },
    Entry { product: "hero", name: "Heroes of the Storm", program: "Hero" },
    Entry { product: "hsb", name: "Hearthstone", program: "WTCG" },
    Entry { product: "rtro", name: "Blizzard Arcade Collection", program: "RTRO" },
    // Other publishers' games the Battle.net app sells.
    Entry { product: "auks", name: "Call of Duty", program: "AUKS" },
    Entry { product: "btlr", name: "Call of Duty: Black Ops 6", program: "AUKS" },
    Entry { product: "pinta", name: "Call of Duty: Modern Warfare III", program: "AUKS" },
    Entry { product: "nina", name: "Call of Duty: Modern Warfare II", program: "AUKS" },
    Entry { product: "fore", name: "Call of Duty: Vanguard", program: "FORE" },
    Entry { product: "zeus", name: "Call of Duty: Black Ops Cold War", program: "ZEUS" },
    Entry { product: "odin", name: "Call of Duty: Modern Warfare", program: "ODIN" },
    Entry { product: "lazr", name: "Call of Duty: Modern Warfare 2 Campaign Remastered", program: "LAZR" },
    Entry { product: "viper", name: "Call of Duty: Black Ops 4", program: "VIPR" },
    Entry { product: "wlby", name: "Crash Bandicoot 4: It's About Time", program: "WLBY" },
    Entry { product: "lbra", name: "Tony Hawk's Pro Skater 3 + 4", program: "LBRA" },
    Entry { product: "aqua", name: "Avowed", program: "AQUA" },
    Entry { product: "aris", name: "DOOM: The Dark Ages", program: "ARIS" },
    Entry { product: "ark", name: "The Outer Worlds 2", program: "ARK" },
    Entry { product: "scor", name: "Sea of Thieves", program: "SCOR" },
    Entry { product: "malb", name: "Cyberpunk 2077", program: "PERS" },
    Entry { product: "lyra", name: "The Witcher 3: Wild Hunt", program: "URSA" },
];

pub fn find(product: &str) -> Option<&'static Entry> {
    CATALOG.iter().find(|e| e.product == product)
}

/// The id the official client starts a product with (`-uid`), where its catalog has another one than the product's name.
pub fn launch_uid(product: &str) -> &str {
    match product {
        "wow_anniversary" => "wow_classic_anniversary",
        "wowt" => "wow_ptr",
        "wowxptr" => "wow_ptr_x",
        "d3" => "diablo3",
        "drtl" => "d1",
        "drtl2" => "d1h",
        "w3-legacy-tft" => "w3_legacy",
        "war1" => "w1",
        "w2bn" => "w2",
        "pro" => "prometheus",
        "hero" => "heroes",
        "hsb" => "hs_beta",
        "lazr" => "lazarus",
        p => p,
    }
}

/// The argument that makes a game log in with the saved login. The others look for it on their own, or have it among
/// the arguments of their product configuration (Diablo IV).
pub fn login_argument(product: &str) -> Option<&'static str> {
    match product {
        "anbs" | "malb" | "lyra" => Some("-launcherlogin"),
        "s2" | "hero" => Some("-sso=1"),
        "d3" => Some("OnlineService.SSO=true"),
        p => p.starts_with("wow").then_some("-launcherlogin"),
    }
}

/// A game a friend can be playing that this launcher cannot install. Known by name so the badge reads right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Other {
    pub program: &'static str,
    /// Stands in for a product id where a picture is cached.
    pub product: &'static str,
    pub name: &'static str,
}

pub const OTHER_GAMES: &[Other] = &[
    Other { program: "D2", product: "d2", name: "Diablo II" },
    Other { program: "WoWC", product: "wow_classic", name: "World of Warcraft Classic" },
];

pub fn other_game(program: &str) -> Option<&'static Other> {
    OTHER_GAMES.iter().find(|o| o.program.eq_ignore_ascii_case(program))
}

/// Regions a game can be played in: code, name.
pub const REGIONS: &[(&str, &str)] = &[("us", "Americas (US)"), ("eu", "Europe (EU)"), ("kr", "Korea (KR)"), ("tw", "Taiwan (TW)"), ("cn", "China (CN)")];

/// The region someone in this time zone (`Europe/Berlin`) plays in, out of those the launcher can log in to. China has
/// accounts of its own and is only ever chosen by hand.
pub fn region_of_zone(zone: &str) -> &'static str {
    const AMERICAS: [&str; 9] = ["America", "US", "Canada", "Brazil", "Chile", "Mexico", "Pacific", "Australia", "NZ"];
    // Southeast Asia plays on the Americas' servers.
    const SOUTHEAST_ASIA: [&str; 17] = [
        "Bangkok", "Brunei", "Dili", "Ho_Chi_Minh", "Saigon", "Jakarta", "Jayapura", "Kuala_Lumpur", "Kuching", "Makassar", "Manila", "Phnom_Penh", "Pontianak", "Rangoon",
        "Singapore", "Vientiane", "Yangon",
    ];
    const EAST_ASIA: [&str; 11] = ["Asia/Seoul", "ROK", "Asia/Tokyo", "Japan", "Asia/Taipei", "ROC", "Asia/Hong_Kong", "Hongkong", "Asia/Macau", "Asia/Macao", "Asia/Pyongyang"];
    let (area, city) = zone.split_once('/').unwrap_or((zone, ""));
    if AMERICAS.contains(&area) || zone == "Singapore" || (area == "Asia" && SOUTHEAST_ASIA.contains(&city)) {
        "us"
    } else if EAST_ASIA.contains(&zone) {
        "kr"
    } else {
        "eu"
    }
}

/// Where a product sits in a list: WoW versions in the order the official client shows them, then the rest as listed.
pub fn product_order(product: &str) -> usize {
    const WOW: [&str; 11] = ["wow", "wow_classic", "wow_classic_era", "wow_anniversary", "wowf", "wowt", "wowxptr", "wow_beta", "wow_classic_ptr", "wow_classic_era_ptr", "wow_classic_beta"];
    WOW.iter().position(|p| *p == product).or_else(|| CATALOG.iter().position(|e| e.product == product).map(|i| 100 + i)).unwrap_or(1000)
}

/// The game a product belongs to: every WoW version is one game, any other product is its own.
pub fn family_id(product: &str) -> &str {
    if product.starts_with("wow") { "wow" } else { product }
}

pub fn family_name(id: &str) -> &str {
    if id == "wow" { "World of Warcraft" } else { display_name(id) }
}

/// The versions of a game that are offered even when none is installed: every WoW the Battle.net app offers, or the game itself.
pub fn family_products(family: &str) -> Vec<&'static str> {
    match family {
        "wow" => vec!["wow", "wow_classic", "wow_classic_era", "wow_anniversary", "wowf", "wowt", "wowxptr", "wow_beta", "wow_classic_ptr", "wow_classic_era_ptr"],
        _ => CATALOG.iter().filter(|e| e.product == family).map(|e| e.product).collect(),
    }
}

/// A version for testing (test realms and betas) rather than the live game.
pub fn is_test_realm(product: &str) -> bool {
    matches!(product, "wowt" | "wowxptr") || product.ends_with("_ptr") || product.ends_with("_beta")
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

/// Which WoW a friend plays, from the activity text: every WoW reports the same program, but Forever puts its name first
/// ("Forever - PvP - Orgrimmar") and retail starts with the zone.
pub fn wow_product_of(activity: &str) -> &'static str {
    if activity.split(" - ").next().is_some_and(|first| first.trim().eq_ignore_ascii_case("forever")) { "wowf" } else { "wow" }
}

/// Blizzard's own picture of a game, for games that are not installed here (an installed game's icon comes from its
/// executable). Public pictures from the same place the news site gets them.
pub fn icon_url(product: &str) -> Option<&'static str> {
    Some(match product {
        "wow" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt637a995645d7e161/5d48a388a58fc57f3dafd9f1/world-of-warcraft.svg",
        "wowf" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blta54e633734a412c2/6aac55f2ad9209d649562a67/WOW_Forever_Icon_Vector_Infinity.svg",
        "wow_classic" => "https://blz-contentstack-images.akamaized.net/v3/assets/bltf408a0557f4e4998/blt37571e754188d3a5/690cf74294299f52ee853e97/WOW_2.0_Classic_Icon_Vector.svg",
        "wow_classic_era" => "https://blz-contentstack-images.akamaized.net/v3/assets/bltf408a0557f4e4998/blt37571e754188d3a5/690cf74294299f52ee853e97/WOW_2.0_Classic_Icon_Vector.svg",
        "hsb" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt05905fb295358316/5d48a37efbf0e17fc6dafd3c/hearthstone.svg",
        "fenris" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt95aebf4d119210f5/5e543f7e8dc1e51c53168b7a/games-d4-colored.svg",
        "d3" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt698e0e08ea20d402/5d48a37e50ff33032597c101/diablo-iii.svg",
        "osi" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/bltf882f8af9e033fe4/60300f72c6713d4e7a4d4b59/diablo2.svg",
        "hero" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt338ef9c751599624/5d48a37e0927f67fc054705f/heroes-of-the-storm.svg",
        "pro" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt648969725f01df34/622a3969f2c2644f956a8934/Overwatch2.svg",
        "s2" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt9651ec7eb6d443ff/5d48a3880927f67fc0547065/starcraft-ii.svg",
        "s1" => "https://blz-contentstack-images.akamaized.net/v3/assets/bltf408a0557f4e4998/blte2114932bc6a3b4b/60db86c94ff91563ab257a00/starcraft-remastered.svg",
        "w3" => "https://blz-contentstack-images.akamaized.net/v3/assets/bltf408a0557f4e4998/blt750d7977de72501b/6722c7987e4dc1f0272fcd85/game_icon_w3r.svg",
        "w1r" => "https://blz-contentstack-images.akamaized.net/v3/assets/bltf408a0557f4e4998/blt48638c7680ef18e5/6722c0891dee47f43a0cdd08/game_icon_w1r.svg",
        "anbs" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt989ffb415ea874fa/6081aad335bb4d0cbd9c064b/D_Immortal_Icon.svg",
        "rtro" => "https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt8afa8b478d33ba78/60300f9602ccfb4d0f6720b1/icon_game_BlizzardArcade.svg",
        _ => return None,
    })
}

/// The products that have a picture to download.
pub const ICON_PRODUCTS: [&str; 16] = ["wow", "wowf", "wow_classic", "wow_classic_era", "hsb", "fenris", "d3", "osi", "hero", "pro", "s2", "s1", "w3", "w1r", "anbs", "rtro"];

/// A product id in plain words, for picking one in a list: "wow" is Retail, "wowf" is Forever.
pub fn product_label(product: &str) -> String {
    match product {
        "wow" => "Retail",
        "wow_classic" => "Classic",
        "wow_classic_era" => "Classic Era",
        "wowf" => "Forever",
        "wowt" => "PTR",
        "wowxptr" => "XPTR",
        "wow_beta" => "Beta",
        "wow_classic_ptr" => "Classic PTR",
        "wow_classic_era_ptr" => "Classic Era PTR",
        "wow_anniversary" => "Classic Anniversary",
        "wow_classic_beta" => "Classic Beta",
        other => return display_name(other).to_string(),
    }
    .to_string()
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
        "wowxptr" => "XPTR",
        "wow_beta" => "Beta",
        "wow_classic_ptr" => "Classic PTR",
        "wow_classic_era_ptr" => "Classic Era PTR",
        "wow_anniversary" => "Classic Anniversary",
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
    fn a_time_zone_gives_the_region() {
        for (zone, region) in [
            ("Europe/Berlin", "eu"),
            ("Africa/Cairo", "eu"),
            ("Asia/Dubai", "eu"),
            ("UTC", "eu"),
            ("America/Argentina/Buenos_Aires", "us"),
            ("Australia/Sydney", "us"),
            ("Pacific/Auckland", "us"),
            ("Asia/Manila", "us"),
            ("Asia/Yangon", "us"),
            ("Asia/Seoul", "kr"),
            ("Asia/Taipei", "kr"),
        ] {
            assert_eq!(region_of_zone(zone), region, "{zone}");
        }
    }

    #[test]
    fn slugs_and_names() {
        assert_eq!(slug("Diablo II: Resurrected"), "diablo-ii-resurrected");
        assert_eq!(display_name("fenris"), "Diablo IV");
        assert_eq!(display_name("nope"), "nope");
        assert_eq!((product_label("wow").as_str(), product_label("wowf").as_str(), product_label("fenris").as_str(), product_label("nope").as_str()), ("Retail", "Forever", "Diablo IV", "nope"));
        assert_eq!(game_title("wow", Some("12.1.7.71586")), "WoW: Midnight");
        assert_eq!(game_title("wow", Some("11.2.0.1")), "WoW: The War Within");
        assert_eq!(game_title("wowf", Some("1.60.1.71542")), "WoW: Forever");
        assert_eq!(game_title("wow_classic", Some("5.5.1.1")), "WoW: MOP Classic");
        assert_eq!(game_title("wow_classic_era", None), "WoW: Classic Era");
        assert_eq!((game_title("wow_anniversary", None), product_label("wow_classic_era_ptr")), ("WoW: Classic Anniversary".into(), "Classic Era PTR".into()));
        assert_eq!(game_title("fenris", None), "Diablo IV");
        assert_eq!((family_id("wow_classic_era"), family_id("fenris"), family_name("wow")), ("wow", "fenris", "World of Warcraft"));
        assert_eq!(families()[..2], ["wow", "fenris"]);
        assert_eq!(families().iter().filter(|f| **f == "wow").count(), 1, "every WoW is one family");
        assert!(families().len() < CATALOG.len());
        assert!(is_test_realm("wow_classic_era_ptr") && is_test_realm("wowt") && !is_test_realm("wow_classic_era") && !is_test_realm("wowf"));
        let mut ids: Vec<_> = CATALOG.iter().map(|e| e.product).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
    }

    #[test]
    fn games_only_friends_play_are_known_by_name() {
        assert_eq!(other_game("d2").map(|o| o.name), Some("Diablo II"));
        assert!(other_game("Fen").is_none(), "installable games are in the catalog");
        assert!(OTHER_GAMES.iter().all(|o| CATALOG.iter().all(|e| !e.program.eq_ignore_ascii_case(o.program))), "a game is either installable or not");
        assert!(ICON_PRODUCTS.iter().all(|p| icon_url(p).is_some()), "every listed picture has an address");
    }

    #[test]
    fn the_wow_a_friend_plays_follows_the_activity() {
        assert_eq!(wow_product_of("Forever - PvP - Orgrimmar"), "wowf");
        assert_eq!(wow_product_of("Silvermoon City - Blackrock"), "wow");
        assert_eq!(wow_product_of(""), "wow");
    }
}
