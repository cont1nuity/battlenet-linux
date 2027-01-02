use crate::config::{Game, Launcher};
use crate::install::Install;
use anyhow::{Context, Result, bail};
use bnet_proton::{LaunchSpec, Runtime, discover_runtimes, find_runtime};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// Fallback order when a product has no known exe name.
const EXE_NAMES: &[&str] = &["Wow.exe", "WowClassic.exe", "WowT.exe", "WowB.exe", "WowClassicT.exe", "WowClassicB.exe"];

fn product_exe(product: &str) -> Option<&'static str> {
    match product {
        "wow" => Some("Wow.exe"),
        "wow_classic" | "wow_classic_era" | "wowf" => Some("WowClassic.exe"),
        "wowt" | "wowxptr" | "wow_classic_ptr" => Some("WowT.exe"),
        "wow_beta" | "wow_classic_beta" => Some("WowB.exe"),
        _ => None,
    }
}

pub fn find_exe(game_dir: &Path, product: &str, over: Option<&str>) -> Result<PathBuf> {
    if let Some(name) = over {
        let exe = game_dir.join(name);
        // Blizzard's configuration and its file list do not always agree on upper and lower case.
        return Ok(if exe.exists() { exe } else { crate::update::resolve_case(game_dir, &name.replace('/', "\\")) });
    }
    let preferred = product_exe(product).into_iter().chain(EXE_NAMES.iter().copied());
    for name in preferred {
        let p = game_dir.join(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    bail!("no game executable found in {}", game_dir.display())
}

/// Windows path of `root` inside the prefix when it is reachable through drive_c (symlinks included).
pub fn windows_path(prefix: &Path, root: &Path, rel: &Path) -> Option<String> {
    let real_root = root.canonicalize().ok()?;
    let drive_c = prefix.join("pfx").join("drive_c");
    for pf in ["Program Files (x86)", "Program Files", "Games"] {
        let cand = drive_c.join(pf).join(root.file_name()?);
        if cand.canonicalize().ok().as_deref() == Some(real_root.as_path()) {
            let mut s = format!("C:\\{pf}\\{}", root.file_name()?.to_string_lossy());
            for c in rel.components() {
                s.push('\\');
                s.push_str(&c.as_os_str().to_string_lossy());
            }
            return Some(s);
        }
    }
    None
}

pub fn pick_runtime(name: Option<&str>) -> Result<Runtime> {
    match name {
        Some(n) => find_runtime(n).with_context(|| format!("Proton runtime '{n}' not found (see `bnet-client runtimes`)")),
        None => discover_runtimes().into_iter().next().context("no Proton runtime found (see `bnet-client runtimes`)"),
    }
}

/// A list like `PATH` without the entries under `dir`; none when nothing is left.
fn without_dir(list: &std::ffi::OsStr, dir: &Path) -> Option<std::ffi::OsString> {
    let kept: Vec<PathBuf> = std::env::split_paths(list).filter(|p| !p.starts_with(dir)).collect();
    if kept.is_empty() { None } else { std::env::join_paths(kept).ok() }
}

/// Inside an AppImage the launcher's own settings (the bundled GTK, its libraries and data directories) are in the
/// environment. They are for the launcher only: Proton and its container runtime must see the system's.
pub fn leave_appimage(cmd: &mut std::process::Command) {
    let Some(dir) = std::env::var_os("APPDIR").map(PathBuf::from) else { return };
    for k in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "GDK_BACKEND", "GTK_THEME", "GTK_PATH", "GTK_EXE_PREFIX", "GTK_DATA_PREFIX", "GTK_IM_MODULE_FILE", "GDK_PIXBUF_MODULE_FILE", "GSETTINGS_SCHEMA_DIR", "GI_TYPELIB_PATH", "GIO_EXTRA_MODULES"] {
        cmd.env_remove(k);
    }
    for k in ["PATH", "LD_LIBRARY_PATH", "XDG_DATA_DIRS", "PYTHONPATH", "PERL5LIB", "QT_PLUGIN_PATH"] {
        match std::env::var_os(k) {
            Some(v) => match without_dir(&v, &dir) {
                Some(rest) => cmd.env(k, rest),
                None => cmd.env_remove(k),
            },
            None => continue,
        };
    }
}

/// Opens a file, folder or address with the desktop's default program, without the launcher's own libraries in its way.
pub fn open_with_desktop(target: impl AsRef<std::ffi::OsStr>) {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(target).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    leave_appimage(&mut cmd);
    let _ = cmd.spawn();
}

/// The `GAMEID` for umu: the game's own (Lutris also calls it `UMU_ID`), else the one Lutris and umu use for most games.
fn umu_id(env: &BTreeMap<String, String>) -> &str {
    ["GAMEID", "UMU_ID"].iter().find_map(|k| env.get(*k).filter(|v| !v.is_empty())).map_or("umu-default", String::as_str)
}

/// The id in umu's `GAMEID` (`umu-<id>`), read as umu does: Proton names the window class `steam_app_<id>` by it.
fn game_id(gameid: &str) -> &str {
    gameid.strip_prefix("umu-").filter(|id| !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '_')).unwrap_or("0")
}

/// The game's environment. NVIDIA keeps the compiled shaders of all games in one cache of 1 GB, which a single big game
/// overfills, so each prefix gets a bigger one of its own. A folder the game or the system names keeps its own limit.
fn environment(game: &Game, prefix: &Path, set: impl Fn(&str) -> bool) -> BTreeMap<std::ffi::OsString, std::ffi::OsString> {
    let (path, size) = ("__GL_SHADER_DISK_CACHE_PATH", "__GL_SHADER_DISK_CACHE_SIZE");
    let ours = !set(path) && !game.env.contains_key(path);
    let cache = [(path, prefix.into()), (size, "10737418240".into())];
    let cache = cache.into_iter().filter(|(k, _)| ours && !set(k)).map(|(k, v)| (k.into(), v));
    cache.chain(game.env.iter().map(|(k, v)| (k.into(), v.into()))).collect()
}

pub(crate) fn build(game: &Game, exe_arg: PathBuf, cwd: Option<PathBuf>, args: Vec<String>) -> Result<std::process::Command> {
    let prefix = game.prefix.clone().context("no prefix configured for this game (bnet-client add --prefix ...)")?;
    let runtime = pick_runtime(game.runtime.as_deref())?;
    std::fs::create_dir_all(&prefix)?;
    let env = environment(game, &prefix.canonicalize()?, |k| std::env::var_os(k).is_some());
    let mut s = LaunchSpec::new(runtime, prefix, exe_arg);
    s.cwd = cwd;
    s.args = args.into_iter().map(Into::into).collect();
    s.env = env;
    s.game_id = game_id(umu_id(&game.env)).into();
    let mut cmd = match game.launcher {
        Launcher::Proton => s.command(),
        Launcher::Umu => {
            let mut c = std::process::Command::new("umu-run");
            c.arg(&s.exe).args(&s.args);
            c.env("WINEPREFIX", &s.prefix);
            c.env("PROTONPATH", &s.runtime.dir);
            c.env("GAMEID", umu_id(&game.env));
            for (k, v) in &s.env {
                c.env(k, v);
            }
            if let Some(d) = &s.cwd {
                c.current_dir(d);
            }
            c
        }
    };
    leave_appimage(&mut cmd);
    Ok(cmd)
}

/// The arguments the game starts with, in the order the official client passes them.
fn start_args(game: &Game) -> Vec<String> {
    if !game.uses_launcher_login() {
        return game.args.clone();
    }
    let mut args: Vec<String> = crate::catalog::login_argument(&game.product).map(String::from).into_iter().collect();
    args.extend(game.args.iter().cloned());
    args.extend(["-uid".to_string(), crate::catalog::launch_uid(&game.product).to_string()]);
    args
}

/// Whether the program of the game is there.
pub(crate) fn installed(game: &Game) -> bool {
    Install::open(&game.root).is_ok_and(|i| find_exe(&i.play_dir(&game.product), &game.product, game.exe.as_deref()).is_ok_and(|p| p.is_file()))
}

/// Command line for the game.
pub fn command(game: &Game, extra_args: &[String]) -> Result<std::process::Command> {
    let inst = Install::open(&game.root)?;
    let game_dir = inst.play_dir(&game.product);
    let exe = find_exe(&game_dir, &game.product, game.exe.as_deref())?;
    let prefix = game.prefix.clone().context("no prefix configured for this game (bnet-client add --prefix ...)")?;
    // Same Windows path as the Battle.net app uses keeps the game's shared-memory key stable.
    let rel_exe = exe.strip_prefix(&game.root).unwrap_or(&exe).to_path_buf();
    let exe_arg = match windows_path(&prefix, &game.root, &rel_exe) {
        Some(w) => PathBuf::from(w),
        None => exe.clone(),
    };
    let mut args = start_args(game);
    args.extend(extra_args.iter().cloned());
    build(game, exe_arg, Some(game_dir), args)
}

/// True when a Windows process under this install root is alive.
pub fn game_running_for(game: &Game) -> bool {
    crate::update::game_running(&game.root)
}

/// The names of those of `games` that run, whoever started them. A version without its program has no folder to tell it by.
pub fn running(games: &BTreeMap<String, Game>) -> Vec<String> {
    let roots = crate::update::running_in(games.values().map(|g| g.root.as_path()));
    let runs = |g: &Game| roots.contains(&g.root.as_path()) && installed(g) && crate::update::runs_here(&g.root, &own_dir(g), false);
    games.iter().filter(|(_, g)| runs(g)).map(|(n, _)| n.clone()).collect()
}

/// The folder of the game's own programs: other versions can run from the same install root. Also known while
/// `.build.info` cannot be read.
fn own_dir(game: &Game) -> PathBuf {
    Install { root: game.root.clone(), info: Default::default() }.play_dir(&game.product)
}

/// Asks the game to quit (SIGTERM), then kills what is left after `grace`. Other versions in its folder go on.
/// `false`: no program of it ran, Proton at most, so it may still come up.
pub fn stop_game(game: &Game, grace: std::time::Duration) -> Result<bool> {
    let signal = |sig: &str, pids: &[u32]| {
        let _ = std::process::Command::new("kill").arg(sig).args(pids.iter().map(u32::to_string)).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    };
    let dir = own_dir(game);
    let pids = crate::update::game_pids(&game.root, &dir);
    if pids.is_empty() {
        return Ok(false);
    }
    let ran = crate::update::runs_here(&game.root, &dir, true);
    signal("-TERM", &pids);
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline {
        if !crate::update::runs_here(&game.root, &dir, true) {
            return Ok(ran);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    signal("-KILL", &crate::update::game_pids(&game.root, &dir));
    Ok(true)
}

/// Starts the game, logging its output to `log` when given.
pub fn start(game: &Game, extra_args: &[String], log: Option<&Path>) -> Result<std::process::Child> {
    // Its files may be being deleted or replaced, by another launcher too.
    let _lock = crate::update::lock_folder(&game.root)?;
    let mut cmd = command(game, extra_args)?;
    let dropped = crate::fresh::drop_unfinished(&game.root);
    if let Some((mut f, f2)) = log.and_then(|p| std::fs::File::create(p).ok()).and_then(|f| f.try_clone().ok().map(|c| (f, c))) {
        // The game may start all the same.
        if let Err(e) = dropped {
            let _ = std::io::Write::write_all(&mut f, format!("repairing .build.info: {e:#}\n").as_bytes());
        }
        cmd.stdout(f).stderr(f2);
    } else if let Err(e) = dropped {
        eprintln!("repairing .build.info: {e:#}");
    }
    cmd.spawn().context("starting the game")
}

/// Waits until the game that `child` started, or that ran already without one, has ended: its own programs are gone for `quiet`, as one of them may only
/// start the next. Proton can stay longer, until every other program in the Wine prefix has ended, the Battle.net app
/// included. It is left alone: another version of the game may be starting beside it.
pub fn wait(game: &Game, mut child: Option<&mut std::process::Child>, quiet: std::time::Duration) -> std::io::Result<()> {
    let dir = own_dir(game);
    let mut last_seen = child.is_none().then(std::time::Instant::now);
    while child.as_mut().map_or(Ok(None), |c| c.try_wait())?.is_none() {
        if crate::update::runs_here(&game.root, &dir, true) {
            last_seen = Some(std::time::Instant::now());
        } else if last_seen.is_some_and(|t| t.elapsed() >= quiet) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn appimage_entries_are_dropped_from_path_lists() {
        let dir = Path::new("/tmp/.mount_abc");
        let list = std::env::join_paths(["/tmp/.mount_abc/usr/bin", "/usr/bin", "/tmp/.mount_abc/usr/lib/x", "/bin"]).unwrap();
        assert_eq!(without_dir(&list, dir).unwrap(), std::ffi::OsString::from("/usr/bin:/bin"));
        // a sibling directory with the same beginning is not under it
        let near = std::env::join_paths(["/tmp/.mount_abcd/usr/bin"]).unwrap();
        assert_eq!(without_dir(&near, dir).unwrap(), near);
        let only = std::env::join_paths(["/tmp/.mount_abc/usr/lib"]).unwrap();
        assert_eq!(without_dir(&only, dir), None);
    }

    #[test]
    fn games_start_with_the_arguments_the_official_client_passes() {
        let game = |product: &str, launcher_login: bool, args: &[&str]| {
            let args = args.iter().map(|a| a.to_string()).collect();
            Game { product: product.into(), root: "/g".into(), region: "eu".into(), prefix: None, runtime: None, launcher: Launcher::Proton, launcher_login, launch_key: None, exe: None, args, env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None }
        };
        let line = |product: &str, launcher_login: bool, args: &[&str]| start_args(&game(product, launcher_login, args)).join(" ");
        // As logged by the official client or by the games it started.
        assert_eq!(line("wow", true, &[]), "-launcherlogin -uid wow");
        assert_eq!(line("wow", false, &["-console"]), "-console");
        assert_eq!(line("fenris", false, &["-nostreamline", "-sso", "-launch"]), "-nostreamline -sso -launch -uid fenris");
        assert_eq!(line("s2", false, &["-launch"]), "-sso=1 -launch -uid s2");
        assert_eq!(line("d3", false, &["-launch"]), "OnlineService.SSO=true -launch -uid diablo3");
        assert_eq!(line("hsb", false, &["-launch"]), "-launch -uid hs_beta");
        assert_eq!(line("pro", false, &[]), "-uid prometheus");
        // From its catalog.
        assert_eq!(line("wowt", true, &[]), "-launcherlogin -uid wow_ptr");
        assert_eq!(line("hero", false, &["-launch"]), "-sso=1 -launch -uid heroes");
        assert_eq!(line("w3", false, &["-launch"]), "-launch -uid w3");
        // They need a fresh login each time; the setting is WoW's, and off in the config of every other game.
        assert!(!game("wow", false, &[]).uses_launcher_login() && game("fenris", false, &[]).uses_launcher_login());
        assert_eq!(crate::login::launch_key(&game("s2", false, &[])).unwrap(), "S2");
    }

    #[test]
    fn gameid_is_read_as_umu_reads_it() {
        assert_eq!(game_id("umu-default"), "default");
        assert_eq!(game_id("umu-1234"), "1234");
        for none in ["umu-", "1234", "umu-a b"] {
            assert_eq!(game_id(none), "0", "{none}");
        }
    }

    #[test]
    fn shaders_are_cached_in_the_prefix_unless_told_otherwise() {
        let mut game: Game = toml::from_str("product = \"pro\"\nroot = \"/g\"\nregion = \"eu\"").unwrap();
        let get = |game: &Game, set: &str| {
            let env = environment(game, Path::new("/p"), |k| k == set);
            ["PATH", "SIZE"].map(|k| env.get(std::ffi::OsStr::new(&format!("__GL_SHADER_DISK_CACHE_{k}"))).map(|v| v.to_string_lossy().into_owned()))
        };
        let size = Some("10737418240".to_string());
        assert_eq!(get(&game, ""), [Some("/p".into()), size]);
        assert_eq!(get(&game, "__GL_SHADER_DISK_CACHE_SIZE"), [Some("/p".into()), None], "set for the whole system");
        assert_eq!(get(&game, "__GL_SHADER_DISK_CACHE_PATH"), [None, None], "another folder keeps its own limit");
        game.env.insert("__GL_SHADER_DISK_CACHE_PATH".into(), "/mine".into());
        assert_eq!(get(&game, ""), [Some("/mine".into()), None]);
    }

    #[test]
    fn gameid_comes_from_the_games_environment() {
        let id = |env: &[(&str, &str)]| umu_id(&env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).to_string();
        assert_eq!(id(&[("GAMEID", "umu-1"), ("UMU_ID", "umu-2")]), "umu-1");
        assert_eq!(id(&[("GAMEID", ""), ("UMU_ID", "umu-2")]), "umu-2");
        assert_eq!(id(&[]), "umu-default");
    }

    #[test]
    fn windows_path_follows_symlinked_root() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("disk/World of Warcraft");
        std::fs::create_dir_all(real.join("_retail_")).unwrap();
        let pf = d.path().join("pfx_root/pfx/drive_c/Program Files (x86)");
        std::fs::create_dir_all(&pf).unwrap();
        symlink(&real, pf.join("World of Warcraft")).unwrap();
        let w = windows_path(&d.path().join("pfx_root"), &real, Path::new("_retail_/Wow.exe")).unwrap();
        assert_eq!(w, "C:\\Program Files (x86)\\World of Warcraft\\_retail_\\Wow.exe");
        assert!(windows_path(&d.path().join("other"), &real, Path::new("x")).is_none());
    }

    #[test]
    fn a_game_does_not_start_while_its_folder_is_worked_in() {
        let d = tempfile::tempdir().unwrap();
        let game = Game { product: "wow".into(), root: d.path().into(), region: "eu".into(), prefix: None, runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        let refused = || start(&game, &[], None).unwrap_err().to_string().contains("is working in");
        let lock = crate::update::lock_folder(d.path()).unwrap();
        assert!(refused());
        drop(lock);
        assert!(!refused(), "it fails for what the empty folder lacks");
    }

    #[test]
    fn stop_game_terminates_processes_of_the_root() {
        use crate::config::{Game, Launcher};
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("FakeGameRoot_7f3a");
        std::fs::create_dir(&root).unwrap();
        // A process whose command line looks like a Windows exe under the root folder.
        let mut child = std::process::Command::new("bash").args(["-c", "exec -a 'Z:\\\\FakeGameRoot_7f3a\\\\Fake.exe' sleep 60"]).spawn().unwrap();
        let game = Game { product: "wow".into(), root, region: "eu".into(), prefix: None, runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        let seen = (0..40).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            crate::update::game_running(&game.root)
        });
        assert!(seen, "fake game not detected");
        // Nothing tells whether it is of this install: it is not shown as running, but closing it still works.
        assert!(!crate::update::runs_here(&game.root, &game.root, false) && crate::update::runs_here(&game.root, &game.root, true));
        assert_eq!(crate::update::running_in([d.path(), &game.root].into_iter()), [&game.root]);
        let t = std::time::Instant::now();
        assert!(stop_game(&game, std::time::Duration::from_secs(5)).unwrap());
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "should stop on SIGTERM without waiting for the grace period");
        assert!(child.wait().is_ok());
        assert!(!crate::update::game_running(&game.root));
        assert!(!stop_game(&game, std::time::Duration::from_secs(5)).unwrap(), "nothing to stop");
    }

    #[test]
    fn a_game_has_ended_when_only_proton_is_left() {
        use crate::config::{Game, Launcher};
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Fake Root_9c1e");
        for (dir, product) in [("_retail_", "wow"), ("_classic_", "wow_classic")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(".flavor.info"), format!("Product Flavor!STRING:0\n{product}\n")).unwrap();
        }
        std::fs::write(root.join(".build.info"), "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\neu|1|aa|bb||0|tpr/wow|h|s|tags||t|1.0||wow\n").unwrap();
        assert_eq!(Install::open(&root).unwrap().play_dir("wow"), root.join("_retail_"));
        std::fs::copy("/usr/bin/sleep", root.join("_retail_/Game.exe")).unwrap();
        let game = Game { product: "wow".into(), root: root.clone(), region: "eu".into(), prefix: None, runtime: None, launcher: Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        assert!(installed(&Game { exe: Some("Game.exe".into()), ..game.clone() }) && !installed(&Game { product: "wow_classic".into(), ..game.clone() }));
        let bash = |script: &str| std::process::Command::new("bash").args(["-c", script, "proton", "/games/Fake Root_9c1e/_retail_/Launcher.exe"]).current_dir(root.join("_retail_")).spawn().unwrap();

        // Proton has the game's path as an argument. The launcher in it starts the game by its bare name and closes;
        // two seconds later the game ends, and Proton stays.
        let mut child = bash(r"(exec -a Game.exe ./Game.exe 2) & (exec -a 'Z:\Fake Root_9c1e\_retail_\Launcher.exe' sleep 0.3); wait; sleep 60; true");
        std::fs::copy("/usr/bin/sleep", root.join("_classic_/WowClassic.exe")).unwrap();
        let mut other = bash(r"exec -a 'Z:\a link\Fake Root_9c1e\_classic_\WowClassic.exe' ../_classic_/WowClassic.exe 60");
        let t = std::time::Instant::now();
        wait(&game, Some(&mut child), std::time::Duration::from_secs(1)).unwrap();
        let took = t.elapsed().as_secs_f32();
        assert!((2.4..10.0).contains(&took), "{took}");
        assert!(child.try_wait().unwrap().is_none() && other.try_wait().unwrap().is_none(), "nothing is stopped");

        // A launcher started now finds the other version, not this one, nor one that is not there.
        let of = |product: &str| Game { product: product.into(), exe: None, ..game.clone() };
        // Nor another install in a folder of the same name: closing that one would end this game.
        let twin = d.path().join("other/Fake Root_9c1e");
        std::fs::create_dir_all(twin.join("_classic_")).unwrap();
        for file in [".build.info", "_classic_/.flavor.info", "_classic_/WowClassic.exe"] {
            std::fs::copy(root.join(file), twin.join(file)).unwrap();
        }
        let retail = Game { exe: Some("Game.exe".into()), ..game.clone() };
        let twin = Game { root: twin, ..of("wow_classic") };
        assert!(installed(&twin));
        let games = [("retail", retail), ("classic", of("wow_classic")), ("beta", of("wow_beta")), ("twin", twin.clone())].map(|(n, g)| (n.to_string(), g)).into();
        assert_eq!(running(&games), ["classic"]);
        // When both run, closing one ends its program and its Proton, not those of the other.
        // Both are `C:\...` to Wine, each in its own prefix.
        for (prefix, g) in [("one", &game), ("two", &twin)] {
            let drives = d.path().join(prefix).join("pfx/dosdevices");
            std::fs::create_dir_all(&drives).unwrap();
            symlink(g.root.parent().unwrap(), drives.join("c:")).unwrap();
        }
        let name = r"C:\Fake Root_9c1e\_classic_\WowClassic.exe";
        let start = |script: &str, prefix: &str| {
            let (var, other) = if prefix == "one" { ("WINEPREFIX", "STEAM_COMPAT_DATA_PATH") } else { ("STEAM_COMPAT_DATA_PATH", "WINEPREFIX") };
            let mut bash = std::process::Command::new("bash");
            bash.args(["-c", script, "proton", name]).env(var, d.path().join(prefix)).env_remove(other).spawn().unwrap()
        };
        let mut ended = [start(r#"exec -a "$1" sleep 60"#, "two"), start("sleep 60; true", "two")];
        let mut stays = start("sleep 60; true", "one");
        let both = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            running(&games) == ["classic", "twin"]
        });
        assert!(both, "{:?}", running(&games));
        stop_game(&twin, std::time::Duration::from_secs(5)).unwrap();
        ended.iter_mut().for_each(|c| assert!(c.wait().is_ok()));
        wait(&twin, None, std::time::Duration::from_millis(100)).unwrap();
        assert_eq!(running(&games), ["classic"]);
        assert!(stays.try_wait().unwrap().is_none());
        stays.kill().unwrap();
        stays.wait().unwrap();
        let classic = of("wow_classic");
        let gone = std::thread::spawn(move || wait(&classic, None, std::time::Duration::from_millis(600)).unwrap());

        // Closing it ends its Proton, not the other version, whatever state the shared files are in.
        std::fs::remove_file(root.join(".build.info")).unwrap();
        assert!(!stop_game(&game, std::time::Duration::from_secs(5)).unwrap(), "no program of it ran");
        assert!(child.wait().is_ok());
        assert!(other.try_wait().unwrap().is_none() && crate::update::game_running(&root), "the other version goes on");
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert!(!gone.is_finished());
        other.kill().unwrap();
        other.wait().unwrap();
        gone.join().unwrap();
        // One that ended before the first look is not waited for forever.
        wait(&of("wow_classic"), None, std::time::Duration::from_millis(100)).unwrap();
        assert!(!crate::update::game_running(&root));
    }

    #[test]
    fn exe_by_product_then_fallback() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("WowClassic.exe"), "").unwrap();
        assert_eq!(find_exe(d.path(), "wow", None).unwrap(), d.path().join("WowClassic.exe"));
        assert!(find_exe(&d.path().join("empty"), "wow", None).is_err());
        std::fs::create_dir(d.path().join("x86_64")).unwrap();
        std::fs::write(d.path().join("x86_64/WowT.exe"), "").unwrap();
        let exe = d.path().join("x86_64/WowT.exe");
        assert_eq!(find_exe(d.path(), "wowt", Some("x86_64/WoWT.exe")).unwrap(), exe, "another spelling");
        assert_eq!(find_exe(&d.path().join("empty"), "wowt", exe.to_str()).unwrap(), exe, "a full path");
    }
}
