//! Shows the friends panel with made-up data and no network: `cargo run -p bnet-client-gui --example social_preview`.
use bnet_core::config::{Config, Game, Launcher};
use bnet_core::social::{Chat, Event, Friend, Invite, Status};

fn main() -> Result<(), slint::PlatformError> {
    // The game and Battle.net icons come out of the real files, so the preview uses the installed game when there is one.
    // (a config from before the rename is found too: the preview does not move anyone's folders)
    let path = bnet_core::config::config_path();
    let old = path.with_file_name("config.toml").parent().and_then(|d| d.parent()).map(|b| b.join("bnr/config.toml"));
    let real = [Some(path), old].into_iter().flatten().find_map(|p| Config::load(&p).ok().filter(|c| c.games.contains_key("wow"))).and_then(|c| c.games.get("wow").cloned());
    let dir = std::env::temp_dir().join(format!("bnet-client-preview-{}", std::process::id()));
    let (cfg, state, data) = (dir.join("config"), dir.join("state"), dir.join("data"));
    std::fs::create_dir_all(cfg.join("bnet-client")).unwrap();
    std::fs::create_dir_all(state.join("bnet-client")).unwrap();
    // A saved chat login makes the panel show the list instead of the login prompt.
    if std::env::var_os("BNET_CLIENT_PREVIEW_NO_LOGIN").is_none() {
        std::fs::write(state.join("bnet-client/chat-eu.token"), "EU-0123456789abcdef0123456789abcdef-1").unwrap();
    }
    // A saved game login with a license, so the license list is filled and nothing is looked up.
    // (`BNET_CLIENT_PREVIEW_NO_LOGIN=1` leaves both logins out, so the Log in button and its dialog can be tried.)
    if std::env::var_os("BNET_CLIENT_PREVIEW_NO_LOGIN").is_none() {
        std::fs::write(state.join("bnet-client/login-wow.json"), r#"{"saved_at":0,"account_id":"1","region":"EU","licenses":[{"id":1,"name":"WoW1"},{"id":2,"name":"WoW3"}],"key":"WoW"}"#).unwrap();
        // ... one of them picked for Retail, so the account list shows it.
        std::fs::write(state.join("bnet-client/license-choices.json"), r#"{"1":{"wow":"WoW3"}}"#).unwrap();
    }
    // SAFETY: nothing else is running yet.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &cfg);
        std::env::set_var("XDG_STATE_HOME", &state);
        // The launcher writes its menu entry there; the user's own must keep pointing at the real launcher.
        std::env::set_var("XDG_DATA_HOME", &data);
    }
    let mut c = Config::default();
    c.games.insert(
        "wow".into(),
        Game { product: "wow".into(), root: real.as_ref().map_or_else(|| dir.clone(), |g| g.root.clone()), region: "eu".into(), prefix: real.and_then(|g| g.prefix), runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None },
    );
    // `BNET_CLIENT_PREVIEW_FAVORITES=1` adds a few more games, all of them favorites, to try dragging them around.
    if std::env::var_os("BNET_CLIENT_PREVIEW_FAVORITES").is_some() {
        let base = c.games["wow"].clone();
        for (name, product) in [("d3", "d3"), ("hearthstone", "hsb"), ("warcraft3", "w3")] {
            c.games.insert(name.into(), Game { product: product.into(), ..base.clone() });
        }
        c.settings.favorites = ["hearthstone", "wow", "d3", "warcraft3"].map(String::from).to_vec();
    }
    // `BNET_CLIENT_PREVIEW_SINCE=0.0.1` pretends the launcher was just updated from that version.
    if let Ok(v) = std::env::var("BNET_CLIENT_PREVIEW_SINCE") {
        c.settings.last_seen_version = v;
    }
    c.save(&cfg.join("bnet-client/config.toml")).unwrap();

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
    let f = |id, tag: &str| Friend { id, battletag: tag.into(), name: None, note: None, since: None, favorite: id % 2 == 0, real_id: false };
    let p = |account, status, activity: Option<&str>, avatar, ago_h: Option<u64>| Event::Presence { account, status, activity: activity.map(String::from), avatar, last_online: ago_h.map(|h| now - h * 3_600_000_000), game: activity.and_then(|a| if a.starts_with("World") { Some("WoW".to_string()) } else if a == "Hearthstone" { Some("WTCG".to_string()) } else if a.starts_with("Inferno") { Some("ANBS".to_string()) } else { None }) };
    let m = |peer, from, text: &str, t, p| Chat { peer, from, text: text.into(), time_us: t, position: p };
    let events = vec![
        p(1, Status::Online, None, Some(1), None),
        Event::Online { account: 1, battletag: Some("Preview#0001".into()) },
        Event::Friends(vec![Friend { note: Some("Met in a Mythic+ run, plays a healer".into()), since: Some(now / 1_000_000 - 800 * 86_400), ..f(10, "Aria#1111") }, Friend { since: Some(now / 1_000_000 - 9 * 86_400), ..f(11, "Brom#2222") }, f(12, "Cato#3333"), f(13, "Dara#4444"), f(14, "Eliot#5555"), f(15, "Faye#6666")]),
        p(10, Status::Online, Some("World of Warcraft - Stormwind City"), Some(38), None),
        p(11, Status::Online, Some("In App"), Some(225), None),
        p(12, Status::Online, Some("Inferno XV - Westmarch - Pools of Hatred"), Some(408), None),
        p(13, Status::Busy, Some("Hearthstone"), Some(56), None),
        p(14, Status::Offline, None, Some(140), Some(3)),
        p(15, Status::Offline, None, None, Some(24 * 9)),
        Event::Received(vec![Invite { id: 5, name: "Gwen#7777".into(), note: None }]),
        Event::Sent(vec![Invite { id: 6, name: "Hugo#8888".into(), note: None }]),
        Event::Whisper(m(10, 10, "Are you coming to the raid tonight? We still need a healer, and the guild is waiting on a reply from you.", now - 300_000_000, 1)),
        Event::Whisper(m(10, 1, "Yes, give me ten minutes", now - 200_000_000, 2)),
        Event::Whisper(m(10, 10, "Great!", now - 100_000_000, 3)),
        Event::Whisper(m(11, 11, "ping", now - 50_000_000, 1)),
        Event::Whisper(m(11, 11, "ping again", now - 40_000_000, 2)),
    ];
    let mut events = events;
    for i in 0..40u64 {
        events.push(Event::Whisper(m(12, if i % 3 == 0 { 1 } else { 12 }, &format!("message number {i} in a long conversation"), now - (60 - i) * 1_000_000, i + 1)));
    }
    bnet_client_gui::run_preview(events)
}
