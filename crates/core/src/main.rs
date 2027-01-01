use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use bnet_core::config::{Config, Game, Launcher, config_path};
use bnet_core::install::Install;
use bnet_core::{launch, login, social, update};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "bnet-client", about = "Battle.net game manager: update installs and launch them with Proton")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List Proton runtimes found on this machine
    Runtimes,
    /// Register an existing install
    Add {
        name: String,
        /// Install root (the directory holding .build.info)
        #[arg(long)]
        root: PathBuf,
        #[arg(long, default_value = "wow")]
        product: String,
        /// Default: the region in the settings
        #[arg(long)]
        region: Option<String>,
        /// Proton prefix (default: the one the game sits in, else the one set for new games, else the one it had before it was removed, else a new one)
        #[arg(long)]
        prefix: Option<PathBuf>,
        /// Runtime name, substring or path (default: newest found)
        #[arg(long)]
        runtime: Option<String>,
        /// Executable inside the game directory, overrides the per-product default
        #[arg(long)]
        exe: Option<String>,
        #[arg(long, value_enum, default_value = "proton")]
        launcher: Launcher,
        /// Extra environment, KEY=VALUE, repeatable
        #[arg(long = "env", value_parser = parse_env)]
        env: Vec<(String, String)>,
    },
    /// Show configured games
    List,
    /// Compare installed and latest builds
    Status { name: Option<String> },
    /// Update an install to the latest build
    Update {
        name: Option<String>,
        /// Only report what would be downloaded
        #[arg(long)]
        dry_run: bool,
        /// Run even when the build looks current
        #[arg(long)]
        force: bool,
        #[arg(long, default_value_t = 16)]
        jobs: usize,
        /// Limit download speed in KiB/s (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        limit_kbps: u64,
    },
    /// Install a game from Blizzard's servers (see `bnet-client games` for names)
    Install {
        product: String,
        /// Where to put it (default: ~/Games/<game name>)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Default: the system's language or the closest one the game has
        #[arg(long)]
        locale: Option<String>,
        /// Default: the region in the settings
        #[arg(long)]
        region: Option<String>,
        /// Proton prefix (default: the one set for new games, else the one it had before it was removed, else a new one)
        #[arg(long)]
        prefix: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
        /// Leave out an optional package by id (e.g. fenris-hd)
        #[arg(long = "skip")]
        skip: Vec<String>,
        /// Also install an optional package that the game does not include by default, by id (e.g. classic-hd)
        #[arg(long = "with")]
        with: Vec<String>,
        /// Only report what would be downloaded
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value_t = 16)]
        jobs: usize,
        /// Limit download speed in KiB/s (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        limit_kbps: u64,
    },
    /// List the games that can be installed
    Games,
    /// Log in once with your Battle.net account (2FA included): covers the game's saved login and chat
    Login {
        name: Option<String>,
        /// Use your own browser and paste the final address instead of the built-in login window
        #[arg(long)]
        paste: bool,
    },
    /// Forget the saved login
    Logout { name: Option<String> },
    /// Show whether a login is saved
    Whoami { name: Option<String> },
    /// Make a fresh game login from the app login (done automatically before every launch)
    Renew { name: Option<String> },
    /// Show or change which WoW license (game account) the game logs in with
    Account {
        name: Option<String>,
        /// Select a license, e.g. WoW2
        #[arg(long)]
        set: Option<String>,
        /// Ask the game service for the BattleTag and every WoW license of the account
        #[arg(long)]
        refresh: bool,
    },
    /// Show your friends and watch chat; an inspection aid for the social connection
    Friends {
        name: Option<String>,
        /// Keep listening for this many seconds
        #[arg(long, default_value_t = 0)]
        watch: u64,
        /// Also fetch the latest conversation's history
        #[arg(long)]
        history: bool,
    },
    /// Start the game through Proton
    Launch {
        name: Option<String>,
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
        #[arg(last = true)]
        args: Vec<String>,
    },
}

fn parse_env(s: &str) -> Result<(String, String), String> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| "expected KEY=VALUE".to_string())
}

#[tokio::main]
async fn main() -> Result<()> {
    bnet_core::config::migrate_legacy_dirs();
    let cli = Cli::parse();
    let path = config_path();
    let mut cfg = Config::load(&path)?;
    match cli.cmd {
        Cmd::Runtimes => {
            for r in bnet_proton::discover_runtimes() {
                println!("{}\t{}", r.name, r.dir.display());
            }
        }
        Cmd::Add { name, root, product, region, prefix, runtime, exe, launcher, env } => {
            let region = region.unwrap_or_else(|| cfg.settings.region.clone());
            let root = root.canonicalize().unwrap_or(root);
            let inst = Install::open(&root)?;
            inst.row(&product)?;
            let launcher_login = product.starts_with("wow");
            let prefix = prefix.or_else(|| cfg.start_prefix(&product, &root)).unwrap_or_else(|| cfg.new_prefix(&product));
            cfg.follow_prefix(&product, &prefix);
            cfg.games.insert(
                name.clone(),
                Game { product, root, region, prefix: Some(prefix), runtime, exe, launcher, launcher_login, launch_key: None, args: vec![], env: env.into_iter().collect(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None },
            );
            cfg.apply_settings();
            cfg.save(&path)?;
            println!("added {name}");
        }
        Cmd::List => {
            for (n, g) in &cfg.games {
                println!("{n}\t{}\t{}\t{}", g.product, g.region, g.root.display());
            }
        }
        Cmd::Status { name } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            let inst = Install::open(&g.root)?;
            let s = update::status(&inst, g).await?;
            println!(
                "{n}: installed {} latest {} ({})",
                s.local_version,
                s.remote_version,
                if s.up_to_date { "up to date" } else { "update available" }
            );
        }
        Cmd::Update { name, dry_run, force, jobs, limit_kbps } => {
            let (_, g) = cfg.pick(name.as_deref())?;
            if jobs == 0 {
                bail!("--jobs must be at least 1");
            }
            let inst = Install::open(&g.root)?;
            let opts = update::Options { dry_run, force, concurrency: jobs, cancel: Default::default(), limiter: bnet_core::throttle::RateLimiter::new(limit_kbps * 1024) };
            update::update(&inst, g, &opts, &update::stderr_reporter).await?;
        }
        Cmd::Games => {
            for e in bnet_core::catalog::CATALOG {
                println!("{:<12} {}", e.product, e.name);
            }
        }
        Cmd::Install { product, dir, locale, region, prefix, name, mut skip, with, dry_run, jobs, limit_kbps } => {
            let region = region.unwrap_or_else(|| cfg.settings.region.clone());
            if jobs == 0 {
                bail!("--jobs must be at least 1");
            }
            let entry = bnet_core::catalog::find(&product).with_context(|| format!("'{product}' is not in the catalog, see `bnet-client games`"))?;
            let remote = bnet_core::fresh::fetch_remote(&region, &product).await?;
            let (info, _) = bnet_core::fresh::installable(&remote).await?;
            if let Some(id) = with.iter().chain(&skip).find(|id| !info.packages.iter().any(|p| p.id == **id)) {
                bail!("{product} has no optional part '{id}'");
            }
            skip.extend(bnet_core::fresh::default_skip(&info.packages).into_iter().filter(|id| !with.contains(id)));
            for p in info.packages.iter().filter(|p| skip.contains(&p.id)) {
                eprintln!("not installed: {} (add it with --with {})", p.title, p.id);
            }
            let locale = locale.unwrap_or_else(|| bnet_core::fresh::default_locale(&info.locales));
            let root = dir.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Games").join(info.folder(&product)));
            let root = bnet_core::fresh::install_root(&root, &product, &info);
            let prefix = prefix.or_else(|| cfg.default_prefix(&product)).unwrap_or_else(|| cfg.new_prefix(&product));
            if !dry_run {
                std::fs::create_dir_all(&prefix)?;
            }
            let prefix = Some(prefix);
            let choice = bnet_core::config::InstallChoice { locale, speech: None, skip: Some(skip), own_folder: false, own: vec![], own_prefix: false, cancelled: false };
            let game = bnet_core::fresh::new_game(&product, &root, &region, prefix, &info, choice.clone());
            let name = name.unwrap_or_else(|| bnet_core::catalog::slug(entry.name));
            if cfg.games.get(&name).is_some_and(|g| !g.same_install(&game)) {
                bail!("'{name}' is another game already; choose a name with --name");
            }
            let opts = update::Options { dry_run, force: true, concurrency: jobs, cancel: Default::default(), limiter: bnet_core::throttle::RateLimiter::new(limit_kbps * 1024) };
            // The launcher may have changed it since.
            let begun = |new: &[String]| {
                let saved = Config::load(&path).and_then(|mut cfg| {
                    cfg.begin_install(&name, &game, new);
                    cfg.save(&path)
                });
                if let Err(e) = saved {
                    eprintln!("could not note the install: {e:#}");
                }
            };
            let first = std::sync::Once::new();
            let rep = |e: update::Event| {
                match &e {
                    update::Event::New(names) => begun(names),
                    update::Event::Progress { .. } => first.call_once(|| begun(&[])),
                    update::Event::Log(_) => {}
                }
                update::stderr_reporter(e);
            };
            bnet_core::fresh::install(&game, &choice, &opts, &rep).await?;
            if !dry_run {
                cfg = Config::load(&path)?;
                cfg.begin_install(&name, &game, &[]);
                cfg.downloads.remove(&name);
                cfg.save(&path)?;
                println!("installed, added as '{name}'");
            }
        }
        Cmd::Login { name, paste } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            let (n, mut g) = (n.to_string(), g.clone());
            let url = login::app_login_url(&g.region);
            let from_window = if paste || login::webview_helper().is_none() {
                if !paste {
                    eprintln!("login window helper not found, falling back to your browser");
                }
                None
            } else {
                println!("Opening the login window...");
                Some(login::web_login(&url)?)
            };
            let input = match from_window {
                Some(t) => t,
                None => {
                    println!("Log in on this page. When it is done it keeps loading or shows an error: that is expected, the login is finished:\n\n  {url}\n");
                    login::open_browser(&url);
                    println!("Then copy the whole address starting with http://localhost:0/?ST=... from the address bar and paste it here:");
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    line
                }
            };
            let s = tokio::task::block_in_place(|| login::finish_login(&g, &n, &input))?;
            g.launcher_login = true;
            cfg.games.insert(n.clone(), g.clone());
            cfg.save(&path)?;
            println!("saved login for account {} ({}); '{n}' now starts logged in", s.account_id, s.region);
            match tokio::task::block_in_place(|| login::lookup_account(&g, &n)) {
                Ok(s) => println!("BattleTag {}, {} WoW licenses", s.battletag.as_deref().unwrap_or("unknown"), s.licenses.len()),
                Err(e) => eprintln!("could not look up the account details: {e:#}"),
            }
        }
        Cmd::Logout { name } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            login::clear_login(g, n)?;
            println!("login removed");
        }
        Cmd::Whoami { name } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            match login::account_login(g, n) {
                Some(s) => println!("{n}: login saved for {} (account {}, {})", s.battletag.as_deref().unwrap_or("unknown BattleTag"), s.account_id, s.region),
                None => println!("{n}: no login saved by bnet-client"),
            }
            println!("registry: {}", login::check_login(g)?);
        }
        Cmd::Account { name, set, refresh } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            if refresh {
                let s = tokio::task::block_in_place(|| login::lookup_account(g, n))?;
                println!("{}: {} licenses found", s.battletag.as_deref().unwrap_or("(no BattleTag)"), s.licenses.len());
            }
            if let Some(acct) = set {
                if launch::game_running_for(g) {
                    bail!("close the game first");
                }
                if bnet_core::catalog::is_test_realm(&g.product) {
                    bail!("a test version (PTR, beta) asks for its game account in the game");
                }
                login::set_game_account(g, &acct)?;
                println!("{n}: now using {acct}");
            }
            println!("current: {}", login::game_account(g)?.unwrap_or_else(|| "(none)".into()));
            println!("licenses: {}", login::license_names(g, n, &g.product).join(", "));
        }
        Cmd::Friends { name, watch, history } => {
            let (_, g) = cfg.pick(name.as_deref())?;
            let creds = tokio::task::block_in_place(|| login::chat_credentials(g))?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let social = social::Social::start(creds, move |e| {
                let _ = tx.send(e);
            });
            let until = tokio::time::Instant::now() + std::time::Duration::from_secs(watch.max(12));
            let mut seen: std::collections::HashMap<u64, social::Status> = Default::default();
            while let Ok(Some(e)) = tokio::time::timeout_at(until, rx.recv()).await {
                match e {
                    social::Event::Online { battletag, .. } => println!("online as {}", battletag.as_deref().unwrap_or("?")),
                    social::Event::SavedLogin(t) => login::save_chat_token(&g.region, t.expose()),
                    social::Event::Friends(f) => println!("{} friends, {} favorites", f.len(), f.iter().filter(|x| x.favorite).count()),
                    social::Event::Received(i) => println!("{} received invitations", i.len()),
                    social::Event::Sent(i) => println!("{} sent invitations", i.len()),
                    social::Event::Unread(u) => println!("{} conversations with unread messages", u.len()),
                    social::Event::Conversations(c) => {
                        println!("{} conversations", c.len());
                        if let (true, Some((peer, _))) = (history, c.first()) {
                            social.send(social::Command::History { peer: *peer });
                        }
                    }
                    social::Event::History { messages, .. } => println!("history: {} messages, newest at {} us, position {}", messages.len(), messages.last().map_or(0, |m| m.time_us), messages.last().map_or(0, |m| m.position)),
                    social::Event::Presence { account, status, .. } => {
                        seen.insert(account, status);
                    }
                    social::Event::Whisper(c) => println!("message in conversation {}: {} characters", c.peer, c.text.chars().count()),
                    social::Event::Failed(e) => println!("failed: {e}"),
                    social::Event::Offline { reason, retrying } => println!("offline: {reason} (retrying: {retrying})"),
                    _ => {}
                }
            }
            let count = |s| seen.values().filter(|x| **x == s).count();
            println!("online {}, away {}, busy {}, offline {}", count(social::Status::Online), count(social::Status::Away), count(social::Status::Busy), count(social::Status::Offline));
        }
        Cmd::Renew { name } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            tokio::task::block_in_place(|| login::refresh_game_login(g, n))?;
            println!("fresh game login stored");
        }
        Cmd::Launch { name, dry_run, args } => {
            let (n, g) = cfg.pick(name.as_deref())?;
            if dry_run {
                println!("{:?}", launch::command(g, &args)?);
                return Ok(());
            }
            if let Err(e) = tokio::task::block_in_place(|| login::prepare_launch(g, n)) {
                eprintln!("could not make a fresh game login ({e:#}); starting with the saved one");
            }
            // Else the game could sign in where another version of it did, or with that one's game account.
            if let Err(e) = tokio::task::block_in_place(|| login::set_region(g, n)) {
                eprintln!("could not set the region the game signs in at ({e:#})");
            }
            let status = launch::start(g, None, &args, None)?.wait()?;
            if !status.success() {
                bail!("game exited with {status}");
            }
        }
    }
    Ok(())
}
