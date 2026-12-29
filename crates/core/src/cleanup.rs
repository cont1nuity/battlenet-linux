//! Deletes what no installed version of a game needs any more: data of older builds and of what was unticked, or a whole version.
use crate::config::Game;
use crate::install::Install;
use crate::select::Wanted;
use crate::update::{Event, Flow, Reporter, agent_running, fetch_manifest, game_running, holds, installed_info, lock_folder, manifest_tag_list, resolve_case, stored_manifest, write_replace};
use anyhow::{Context, Result, bail};
use bnet_casc::Storage;
use bnet_ngdp::buildinfo::{BuildInfoRow, tag_groups};
use bnet_ngdp::cdn::CdnClient;
use bnet_tact::blte::KeyRing;
use bnet_tact::config::BuildConfig;
use bnet_tact::download::DownloadManifest;
use bnet_tact::install::{InstallEntry, InstallManifest};
use bnet_tact::parse_hex_key;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The build configuration a game keeps next to its files.
fn config_text(storage: &Path, key: &str) -> Result<String> {
    let (Some(a), Some(b)) = (key.get(..2), key.get(2..4)) else { bail!("no build key: {key}") };
    Ok(std::fs::read_to_string(storage.join("config").join(a).join(b).join(key))?)
}

pub(crate) fn installed_build(storage: &Path, key: &str) -> Result<BuildConfig> {
    Ok(BuildConfig::parse(&config_text(storage, key)?)?)
}

/// The loose files of the installed build, from the game's own storage.
pub(crate) fn installed_files(root: &Path, build_key: &str, storage: &Storage, keys: &KeyRing) -> Result<InstallManifest> {
    let key = installed_build(root, build_key)?.install.1.context("build config has no install ekey")?;
    Ok(InstallManifest::parse(&stored_manifest(storage, &key, keys).context("the list of files is not readable")?)?)
}

/// What the versions installed in this folder need, by the start of the keys, as the index has them. An error when one
/// of them cannot be read: then nothing may be deleted.
async fn needed(root: &Path, storage: &Storage, rows: &[BuildInfoRow], keys: &KeyRing, cdn: Option<&CdnClient>) -> Result<HashSet<[u8; 9]>> {
    if rows.is_empty() {
        bail!("no version is installed in {}", root.display());
    }
    let (mut needed, mut unknown, mut why) = (HashSet::new(), vec![], None);
    let mut add = async |row: &BuildInfoRow| -> Result<()> {
        let text = config_text(root, &row.build_key)?;
        let key = BuildConfig::parse(&text)?.download.1.context("build config has no download ekey")?;
        // A list missing here is fetched, so an update that waits does not keep everything from being cleaned up.
        let list = match cdn {
            Some(cdn) => fetch_manifest(cdn, &key, keys, Some(storage)).await?,
            None => stored_manifest(storage, &key, keys).context("the list of data is not readable")?,
        };
        let dl = DownloadManifest::parse(&list)?;
        let tags = manifest_tag_list(&dl.tags);
        let wanted = Wanted::new(&tags, &tag_groups(&row.tags));
        let content = dl.entries.iter().filter(|e| wanted.accepts(|t| dl.entry_has_tag(e, t))).map(|e| e.ekey);
        // The manifests themselves are named in the configuration only.
        let named = text.split_whitespace().filter_map(|w| parse_hex_key(w).ok());
        needed.extend(content.chain(named).map(|k| *k.first_chunk::<9>().expect("a key has 16 bytes")));
        Ok(())
    };
    // All of them are named at once, and not one after each new try.
    for row in rows {
        if let Err(e) = add(row).await {
            unknown.push(crate::catalog::product_label(&row.product));
            why.get_or_insert(e);
        }
    }
    match why {
        Some(e) => Err(e.context(format!("what {} needs is not known", unknown.join(", ")))),
        None => Ok(needed),
    }
}

/// The versions there whose build, and with it the data they need, is not known: they have a folder, but are not listed or
/// not installed completely.
fn waiting(inst: &Install) -> Vec<String> {
    let begun = inst.info.rows.iter().filter(|r| r.build_key.is_empty()).map(|r| r.product.clone());
    let mut out: Vec<String> = inst.flavors().into_iter().map(|(_, p)| p).filter(|p| inst.info.product(p).is_none()).chain(begun).collect();
    out.sort();
    out.dedup();
    out
}

/// Those of them without their game program: an install that did not get far, or what an uninstalled version left.
pub fn leftovers(root: &Path) -> Vec<String> {
    let Ok(inst) = Install::open(root) else { return vec![] };
    waiting(&inst).into_iter().filter(|p| crate::launch::find_exe(&inst.play_dir(p), p, None).is_err()).collect()
}

/// An error when a folder in `root` has a mark that does not tell its version: that would count as not there.
pub fn marks_known(root: &Path) -> Result<()> {
    list(root)?.iter().filter(|d| !d.ends_with(LOST_FOUND)).try_for_each(|d| crate::install::marked(d).map(|_| ()))
}

fn none_waiting(products: &[String]) -> Result<()> {
    let names: Vec<String> = products.iter().map(|p| crate::catalog::product_label(p)).collect();
    if !names.is_empty() {
        bail!("some of it may belong to versions that wait for an update or are not installed completely: {}", names.join(", "));
    }
    Ok(())
}

/// The mount points below `dir`. Only this list tells a folder mounted from the same drive.
fn mounts_below(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    Ok(mounts_in(&std::fs::read_to_string("/proc/self/mountinfo")?, &dir.canonicalize()?))
}

fn mounts_in(mountinfo: &str, dir: &Path) -> Vec<PathBuf> {
    // The backslash comes last: what it gives must not be read again.
    let codes = [("\\040", " "), ("\\011", "\t"), ("\\012", "\n"), ("\\134", "\\")];
    let points = mountinfo.lines().filter_map(|l| l.split(' ').nth(4)).map(|m| PathBuf::from(codes.iter().fold(m.to_string(), |m, (code, c)| m.replace(code, c))));
    points.filter(|m| m.starts_with(dir) && m != dir).collect()
}

/// An error when `dir`, a folder below `root`, or something in it is mounted from another place.
fn not_mounted(root: &Path, dir: &Path) -> std::io::Result<()> {
    let dir = dir.canonicalize()?;
    match mounts_below(root)?.iter().find(|m| m.starts_with(&dir)) {
        Some(m) => Err(std::io::Error::other(format!("{} is mounted from another place; unmount it first", m.display()))),
        None => Ok(()),
    }
}

/// An error when the data folder `data` of the install at `root` is really somewhere else: another install may use it.
fn own_data(root: &Path, data: &Path) -> Result<()> {
    let real = data.canonicalize().with_context(|| format!("opening {}", data.display()))?;
    let linked = real != root.canonicalize()?.join(data.strip_prefix(root)?);
    if linked || mounts_below(root)?.iter().any(|m| real.starts_with(m) || m.starts_with(&real)) {
        bail!("its data folder {} is linked or mounted from another place, and another install may use it", data.display());
    }
    Ok(())
}

/// The rows of the versions installed there. An error when others may need data too, except for those `given_up`: the
/// question named them.
fn installed(inst: &Install, given_up: &[String]) -> Result<Vec<BuildInfoRow>> {
    marks_known(&inst.root)?;
    none_waiting(&waiting(inst).into_iter().filter(|p| !given_up.contains(p)).collect::<Vec<_>>())?;
    Ok(inst.info.rows.iter().filter(|r| !r.build_key.is_empty()).cloned().collect())
}

/// The folder of a game's archives and what its installed versions need of them; none for a game of plain files.
async fn archives(inst: &Install, game: &Game, given_up: &[String]) -> Result<Option<(PathBuf, HashSet<[u8; 9]>)>> {
    let rows = installed(inst, given_up)?;
    let remote = crate::fresh::fetch_remote(&game.region, &game.product).await?;
    let root = inst.root.join(installed_info(&remote.cdn, &remote.cdn_entry, &remote.version).await?.storage);
    let data = root.join("data");
    if !data.join("shmem").is_file() {
        return Ok(None);
    }
    own_data(&inst.root, &data)?;
    let needed = needed(&root, &Storage::open(&data)?, &rows, &remote.keys, Some(&remote.cdn)).await?;
    Ok(Some((data, needed)))
}

/// How many bytes `delete_unused` would free.
pub async fn unused(game: &Game, given_up: &[String]) -> Result<u64> {
    Ok(match archives(&Install::open(&game.root)?, game, given_up).await? {
        Some((data, needed)) => Storage::reclaimable(&data, &|k| needed.contains(k))?,
        None => 0,
    })
}

/// Deletes the data that none of the versions installed in the game's folder needs. Stopped, it goes on where it was
/// the next time. No download may be unfinished in the folder: nothing needs its data yet. That of the products
/// `given_up`, which the question named, goes too.
pub async fn delete_unused(game: &Game, given_up: &[String], cancel: &AtomicBool, rep: Reporter<'_>) -> Result<()> {
    no_agent()?;
    let _lock = lock_folder(&game.root)?;
    let inst = Install::open(&game.root)?;
    let Some((data, needed)) = archives(&inst, game, given_up).await? else { return Ok(()) };
    let stop = || cancel.load(Ordering::Relaxed) || game_running(&inst.root) || agent_running();
    // Counted in bytes, but not as `bytes_*`: those are a download's.
    let go_on = |done: u64, total: u64| {
        rep(Event::Progress { done: done as usize, total: total as usize, bytes_done: 0, bytes_total: 0, flow: Flow::default() });
        !stop()
    };
    let freed = Storage::reclaim(&data, &|k| needed.contains(k), &go_on)?;
    rep(Event::Log(format!("{:.1} MiB of unused data deleted", freed as f64 / 1048576.0)));
    if stop() {
        bail!("cancelled");
    }
    Ok(())
}

/// The official client's update program writes into the same storage.
fn no_agent() -> Result<()> {
    if agent_running() {
        bail!("the Battle.net app or its update program (Agent.exe) is running, close it first");
    }
    Ok(())
}

/// Folders with a player's own files, in the folder of a game or of one of its versions.
const PERSONAL: &[&str] = &["WTF", "Interface", "Fonts", "Screenshots", "Maps", "Mods", "Save", "Replays", "players"];

/// What is in `dir`, nothing for a file. One that cannot be read is an error: it may hold what has to stay.
fn list(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::read_dir(dir) {
        Err(e) if matches!(e.kind(), NotADirectory | NotFound) => Ok(vec![]),
        Err(e) => Err(std::io::Error::new(e.kind(), format!("{} cannot be read: {e}", dir.display()))),
        Ok(entries) => entries.map(|e| Ok(e?.path())).collect(),
    }
}

/// The space `dir` takes, without what links in it lead to.
fn disk_size(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter_map(|e| Some((e.path(), e.metadata().ok()?))).map(|(p, m)| if m.is_dir() { disk_size(&p) } else { m.blocks() * 512 }).sum()
}

/// The player's own folders in the install at `root`, those of versions deleted earlier too.
fn personal(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    // Copies too: `WTF.bak`, `Interface - old`.
    let same = |name: &str, own: &str| name.get(..own.len()).is_some_and(|n| n.eq_ignore_ascii_case(own)) && !name[own.len()..].starts_with(char::is_alphanumeric);
    let own = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| PERSONAL.iter().any(|own| same(n, own)));
    let mut found = list(root)?;
    for dir in found.clone().iter().filter(|d| !d.ends_with(LOST_FOUND)) {
        found.extend(list(dir)?);
    }
    found.retain(own);
    found.sort();
    Ok(found)
}

/// What deleting a game takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    pub dir: PathBuf,
    /// It is the last version in its folder, so all of that goes.
    pub last: bool,
    /// The player's own folders in it.
    pub personal: Vec<PathBuf>,
    /// The names of everything else in the folder when all of it goes: somebody may have put more there than the game.
    pub entries: Vec<String>,
    /// What else goes in the version's own folder. Only shown: a game makes new files there itself.
    pub inside: Vec<String>,
    /// Versions whose needs are not known until they are updated: the data shared with them stays.
    pub waiting: Vec<String>,
}

impl Deletion {
    /// What goes by name, as paths in `dir`. With `keep` the player's own folders are not part of it.
    pub fn named(&self, keep: bool) -> Vec<String> {
        let own = self.personal.iter().filter(|_| !keep).filter_map(|p| p.strip_prefix(&self.dir).ok()).map(|p| p.to_string_lossy().into_owned());
        self.entries.iter().cloned().chain(own).collect()
    }
}

/// An error when `root` holds more than one game, so that not everything in it may go.
fn only_the_game(root: &Path, home: Option<PathBuf>) -> Result<()> {
    let real = root.canonicalize()?;
    if real.parent().is_none() || home.and_then(|h| h.canonicalize().ok()).is_some_and(|h| h.starts_with(&real)) {
        bail!("{} holds more than the game", root.display());
    }
    no_install_in(root, 2, false)
}

/// An error when another game is installed below `dir`, set up in the launcher or not, or when a folder there cannot be
/// read. It looks `depth` folders down. A Wine prefix is one too unless `prefix`: it may hold saves of a removed game.
fn no_install_in(dir: &Path, depth: usize, prefix: bool) -> Result<()> {
    if !prefix && ["drive_c", "pfx/drive_c"].iter().any(|c| dir.join(c).is_dir()) {
        bail!("a Wine prefix is inside its folder, in {}", dir.display());
    }
    if depth == 0 {
        return Ok(());
    }
    let folder = |p: &&PathBuf| p.is_dir() && !p.is_symlink() && !p.ends_with("drive_c/windows") && !p.ends_with(LOST_FOUND);
    for sub in list(dir)?.iter().filter(folder) {
        // A version's own folder is not another install.
        if sub.join(".build.info").exists() && !sub.join(".flavor.info").exists() {
            bail!("another game is installed inside its folder, in {}", sub.display());
        }
        no_install_in(sub, depth - 1, prefix)?;
    }
    Ok(())
}

/// What Proton puts into a new Wine prefix: in `drive_c`, and in each folder for programs.
const DRIVE: &[&str] = &["openxr", "ProgramData", "Program Files", "Program Files (x86)", "proton_shortcuts", "users", "vrclient", "windows"];
const PROGRAMS: &[&str] = &["Common Files", "Internet Explorer", "Steam", "Windows Media Player", "Windows NT"];

/// Whether something is installed in the Wine prefix `dir`: a Blizzard game anywhere, or any other program where those go.
/// What cannot be read may be one.
pub fn holds_program(dir: &Path) -> bool {
    let more = |dir: &Path, known: &[&str]| list(dir).map_or(true, |l| l.iter().any(|p| !known.iter().any(|k| p.ends_with(k))));
    // With umu it is one folder down.
    let drives = [dir.join("drive_c"), dir.join("pfx/drive_c")];
    let other = |c: &PathBuf| {
        // Proton's own Steam folder has no games.
        more(c, DRIVE) || ["Program Files", "Program Files (x86)"].iter().map(|p| c.join(p)).any(|p| more(&p, PROGRAMS) || p.join("Steam/steamapps/common").exists())
    };
    dir.join(".build.info").exists() || drives.iter().any(other) || no_install_in(dir, usize::MAX, true).is_err()
}

/// A drive's own folder, which only root may open or delete.
const LOST_FOUND: &str = "lost+found";

pub fn deletion(game: &Game) -> Result<Deletion> {
    let inst = Install::open(&game.root)?;
    if !inst.has(&game.product) {
        bail!("it is not installed in {}", inst.root.display());
    }
    let top = list(&inst.root)?;
    // Such a version would go with the last one.
    marks_known(&inst.root)?;
    let own = inst.play_dir(&game.product);
    let last = inst.info.rows.iter().map(|r| &r.product).chain(&inst.unlisted()).all(|p| *p == game.product);
    if !last && own == inst.root {
        bail!("its files cannot be told from those of the other versions in {}", inst.root.display());
    }
    if own != inst.root && own.is_symlink() {
        bail!("{} is a link to another place; delete the game's files there and then the link", own.display());
    }
    for data in top.iter().filter(|p| p.to_string_lossy().to_lowercase().ends_with("data")) {
        own_data(&inst.root, data)?;
    }
    let dir = if last { &inst.root } else { &own };
    not_mounted(&inst.root, dir)?;
    // One that cannot be opened would stop it halfway.
    for sub in list(dir)?.iter().filter(|p| p.is_dir() && !p.is_symlink() && !p.ends_with(LOST_FOUND)) {
        std::fs::read_dir(sub).with_context(|| format!("opening {}", sub.display()))?;
    }
    let kept = personal(&inst.root)?;
    let stays = |p: &PathBuf| kept.contains(p) || p.ends_with(LOST_FOUND) || list(p).is_ok_and(|l| !l.is_empty() && l.iter().all(|c| kept.contains(c)));
    // The game's programs last: what somebody else put there should be seen.
    let names = |found: &[PathBuf]| {
        let mut names: Vec<String> = found.iter().filter(|p| !stays(p)).filter_map(|p| p.strip_prefix(dir).ok()).map(|n| n.to_string_lossy().into_owned()).collect();
        names.sort_by_key(|n| (n.to_lowercase().ends_with(".dll") || n.to_lowercase().ends_with(".exe"), n.clone()));
        names
    };
    let mut entries = vec![];
    if last {
        only_the_game(&inst.root, std::env::var_os("HOME").map(PathBuf::from))?;
        entries = names(&top);
    } else {
        no_install_in(&own, 2, false)?;
    }
    let inside = if own == inst.root { vec![] } else { names(&list(&own)?) };
    // With the last version all of it goes.
    let waiting = waiting(&inst).iter().filter(|p| !last && **p != game.product).map(|p| crate::catalog::product_label(p)).collect();
    Ok(Deletion { dir: dir.clone(), last, personal: kept.into_iter().filter(|p| p.starts_with(&own)).collect(), entries, inside, waiting })
}

/// Deletes the game: its version's folder and the data no other version needs, or everything when it is the last one.
/// With `keep` the player's own folders stay. `shared` is false while another version has an unfinished download: nothing
/// lists what that needs yet, so the shared data stays. `last` is whether the question said that everything goes, and
/// `asked` what it named. Stopped or failed, it goes on where it was the next time.
pub async fn delete_version(game: &Game, keep: bool, last: bool, asked: &[String], shared: bool, cancel: &AtomicBool, rep: Reporter<'_>) -> Result<()> {
    if game_running(&game.root) {
        bail!("the game is running");
    }
    no_agent()?;
    let lock = lock_folder(&game.root)?;
    // Gone already, the last time: only the shared data is left to do.
    let what = if Install::open(&game.root)?.has(&game.product) { Some(deletion(game)?) } else { None };
    if what.as_ref().is_some_and(|d| d.last && !last) {
        bail!("it is the only version left in its folder now, so more would go than you were asked about; delete it again");
    }
    // A folder counts as named when something in it was: that may be gone already.
    let new = what.as_ref().and_then(|d| d.named(keep).into_iter().find(|n| !asked.iter().any(|a| Path::new(a).starts_with(n))));
    if let Some(new) = new {
        bail!("{new} is in its folder now, which you were not asked about; delete it again");
    }
    if what.as_ref().is_some_and(|d| d.last && !shared) {
        bail!("another version in its folder has an unfinished download; finish or cancel that first");
    }
    let before = what.map(|d| (disk_size(&d.dir), d.dir));
    let stop = || {
        let why = if cancel.load(Ordering::Relaxed) {
            "cancelled"
        } else if game_running(&game.root) {
            "the game was started meanwhile"
        } else if agent_running() {
            "the Battle.net app or its update program (Agent.exe) was started meanwhile"
        } else {
            return Ok(());
        };
        Err(std::io::Error::other(why))
    };
    let all = delete_files(game, keep, &stop);
    if let Some((size, dir)) = before {
        let freed = size.saturating_sub(disk_size(&dir)) as f64 / 1048576.0;
        let left: Vec<_> = list(&dir).unwrap_or_default().iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        rep(Event::Log(format!("{freed:.1} MiB deleted in {}; still there: {}", dir.display(), if left.is_empty() { "nothing".into() } else { left.join(", ") })));
    }
    if all? {
        return Ok(());
    }
    drop(lock);
    let known = if shared { none_waiting(&waiting(&Install::open(&game.root)?)) } else { Err(anyhow::anyhow!("another version has an unfinished download")) };
    if let Err(e) = known {
        // The question said so.
        rep(Event::Log(format!("the shared data stays: {e}")));
        return Ok(());
    }
    delete_unused(game, &[], cancel, rep).await
}

/// The part of `delete_version` before the shared data. True when that is gone too.
fn delete_files(game: &Game, keep: bool, stop: &dyn Fn() -> std::io::Result<()>) -> Result<bool> {
    let mut inst = Install::open(&game.root)?;
    if !inst.has(&game.product) {
        // Done already, the last time.
        return Ok(false);
    }
    let what = deletion(game)?;
    // All the way down, which takes too long for the question.
    no_install_in(&what.dir, usize::MAX, false)?;
    let mut kept = personal(&inst.root)?;
    kept.retain(|p| keep || !what.personal.contains(p));
    // Its program goes just before the mark: without it, it would not count as a version that is still there.
    let own = inst.play_dir(&game.product);
    // One that is really somewhere else is not the game's.
    let inside = |p: &PathBuf| p.canonicalize().is_ok_and(|p| own.canonicalize().is_ok_and(|own| p.starts_with(own)));
    let program = crate::launch::find_exe(&own, &game.product, None).ok().filter(inside);
    let only_listed = program.is_none();
    let own: Vec<PathBuf> = program.into_iter().chain([own.join(".flavor.info")]).collect();
    if what.last {
        // The list goes after them, and what fills in its product after that: until then it can be deleted again.
        clear(&inst.root, &own.into_iter().chain([inst.root.join(".build.info"), inst.root.join(".product.db")]).collect::<Vec<_>>(), kept, stop)?;
        return Ok(true);
    }
    stop()?;
    if only_listed {
        // Without a program only the list tells that it is there, so the files go before that.
        empty_folder(&what.dir, &[kept.as_slice(), &own].concat(), stop)?;
    }
    // The list first: a folder it does not name blocks deleting shared data and can be deleted again, a name without its folder cannot.
    inst.info.rows.retain(|r| r.product != game.product);
    let list = inst.root.join(".build.info");
    write_replace(&list, inst.info.render().as_bytes()).with_context(|| format!("writing {}", list.display()))?;
    clear(&what.dir, &own, kept, stop)?;
    Ok(false)
}

/// Deletes `dir` except for `kept`. The files `markers`, which tell what is installed there, go last and in this order, so
/// that a run that failed can be repeated.
fn clear(dir: &Path, markers: &[PathBuf], mut kept: Vec<PathBuf>, stop: &dyn Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    kept.extend_from_slice(markers);
    not_mounted(dir, dir)?;
    empty_folder(dir, &kept, stop)?;
    for marker in markers {
        match std::fs::remove_file(marker) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // It stays when something in it was kept, or when it is a drive's own folder.
        let _ = marker.parent().map(std::fs::remove_dir);
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

/// Deletes what is in `dir` except for `kept`. Links go, not what they lead to; nothing goes when something is mounted there.
pub fn empty(dir: &Path, kept: &[PathBuf]) -> std::io::Result<()> {
    not_mounted(dir, dir)?;
    empty_folder(dir, kept, &|| Ok(()))
}

fn empty_folder(dir: &Path, kept: &[PathBuf], stop: &dyn Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        stop()?;
        let e = e?;
        let (path, is_dir) = (e.path(), e.file_type()?.is_dir());
        if kept.iter().any(|k| k.starts_with(&path)) {
            if is_dir && !kept.contains(&path) {
                empty_folder(&path, kept, stop)?;
            }
        } else if path.ends_with(LOST_FOUND) {
            continue;
        } else if is_dir {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Deletes the loose files of `product` that its build `old` had and `new` dropped, unless somebody changed them. Those `new`
/// has for its tags so far stay when `tags` has fewer: nobody was asked about them.
pub(crate) fn remove_files(inst: &Install, product: &str, old: &InstallManifest, new: &InstallManifest, tags: &str) -> Result<()> {
    let dir = &inst.play_dir(product);
    if *dir == inst.root && inst.info.rows.len() > 1 {
        // They can be another version's too.
        return Ok(());
    }
    let before = &inst.row(product)?.tags;
    // A linked folder leads to files that are not the game's.
    let inside = |p: &Path| p.parent().and_then(|p| p.canonicalize().ok()).is_some_and(|p| dir.canonicalize().is_ok_and(|dir| p.starts_with(dir)));
    let names: HashSet<String> = accepted(new, tags).iter().chain(&accepted(new, before)).map(|e| e.name.to_lowercase()).collect();
    for e in accepted(old, before).into_iter().filter(|e| !names.contains(&e.name.to_lowercase())) {
        let path = resolve_case(dir, &e.name);
        if inside(&path) && holds(&path, &e.ckey) && std::fs::remove_file(&path).is_ok() {
            // Folders go once they are empty.
            for up in path.ancestors().skip(1).take_while(|up| up != dir) {
                if std::fs::remove_dir(up).is_err() {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn accepted<'a>(man: &'a InstallManifest, tags: &str) -> Vec<&'a InstallEntry> {
    let wanted = Wanted::new(&manifest_tag_list(&man.tags), &tag_groups(tags));
    man.entries.iter().filter(|e| wanted.accepts(|t| man.entry_has_tag(e, t))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bnet_tact::{Key, hex_key};
    use md5::{Digest, Md5};

    const HEADER: &str = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";

    fn blob(content: &[u8]) -> (Key, Vec<u8>) {
        let blob = [b"BLTE\0\0\0\0N", content].concat();
        (Md5::digest(&blob).into(), blob)
    }

    /// The tags of a manifest whose first entry is English and second German; a third is both.
    fn tags() -> Vec<u8> {
        [b"enUS\0\0\x03".as_slice(), &[0b1010_0000], b"deDE\0\0\x03", &[0b0110_0000]].concat()
    }

    /// Writes .build.info with `rows` of build key, tags and product.
    fn write_info(root: &Path, rows: &[(&str, &str, &str)]) -> Install {
        let rows: String = rows.iter().map(|(key, tags, product)| format!("\neu|1|{key}|bb||p|h|s|{tags}|1.0||{product}")).collect();
        std::fs::write(root.join(".build.info"), format!("{HEADER}{rows}\n")).unwrap();
        Install::open(root).unwrap()
    }

    #[test]
    fn only_data_no_installed_version_needs_is_deleted() {
        let d = tempfile::tempdir().unwrap();
        let (root, data) = (d.path().join("Data"), d.path().join("Data/data"));
        Storage::create(&data, "c:/x/Data/data").unwrap();
        let store = |blobs: &[&(Key, Vec<u8>)]| {
            let mut up = Storage::open(&data).unwrap().begin_update().unwrap();
            blobs.iter().for_each(|(k, b)| up.append(k, b).unwrap());
            up.commit().unwrap();
        };
        // Two versions with three pieces of content each, and one piece an older build left.
        let content: Vec<_> = (0..7u8).map(|n| blob(&[n; 5000])).collect();
        store(&content.iter().collect::<Vec<_>>());
        for (n, build) in ["aa11", "bb22"].into_iter().enumerate() {
            let entries: Vec<u8> = content[n * 3..n * 3 + 3].iter().flat_map(|(k, _)| [k.as_slice(), &[0; 6]].concat()).collect();
            let list = blob(&[b"DL\x01\x10\0\0\0\0\x03\0\x02".as_slice(), &entries, &tags()].concat());
            store(&[&list]);
            let dir = root.join("config").join(&build[..2]).join(&build[2..]);
            std::fs::create_dir_all(&dir).unwrap();
            let key = hex_key(&list.0);
            std::fs::write(dir.join(build), format!("root = {key}\nencoding = {key} {key}\ninstall = {key} {key}\ndownload = {key} {key}\n")).unwrap();
        }
        let has = || content.iter().map(|(k, b)| Storage::open(&data).unwrap().read_blob(k).is_ok_and(|r| r == *b)).collect::<Vec<_>>();

        let free = |inst: &Install| {
            let needed = tokio::runtime::Runtime::new()?.block_on(needed(&root, &Storage::open(&data)?, &inst.info.rows, &KeyRing::new(), None))?;
            anyhow::Ok(Storage::reclaim(&data, &|k| needed.contains(k), &|_, _| true)?)
        };
        let unreadable = write_info(d.path(), &[("aa11", "enUS", "wow"), ("cc33", "deDE", "wowt")]);
        let e = format!("{:#}", free(&unreadable).unwrap_err());
        assert!(e.contains("what PTR needs") && e.contains("No such file"), "it says why: {e}");
        // An install that was cancelled has no build: it is named, and does not keep another version from being deleted.
        let begun = write_info(d.path(), &[("aa11", "enUS", "wow"), ("", "deDE", "wowt")]);
        assert_eq!((waiting(&begun), leftovers(d.path())), (vec!["wowt".to_string()], vec!["wowt".to_string()]));
        assert!(installed(&begun, &[]).is_err());
        assert_eq!(installed(&begun, &["wowt".into()]).unwrap().iter().map(|r| r.product.as_str()).collect::<Vec<_>>(), ["wow"]);
        assert_eq!(has(), [true; 7]);

        let inst = write_info(d.path(), &[("aa11", "enUS", "wow"), ("bb22", "deDE", "wowt")]);
        assert!(free(&inst).unwrap() > 15000);
        assert_eq!(has(), [true, false, true, false, true, true, false]);
        // The lists are kept too.
        assert_eq!(free(&inst).unwrap(), 0);
    }

    fn game(root: &Path, product: &str) -> Game {
        Game { product: product.into(), root: root.into(), region: "eu".into(), prefix: None, runtime: None, launcher: crate::config::Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None }
    }

    /// WoW in `root`: the shared data and a folder for each of `versions`, named after its product.
    fn wow(root: &Path, versions: &[&str]) {
        std::fs::create_dir_all(root.join("Data/data")).unwrap();
        for v in versions {
            std::fs::create_dir_all(root.join(v)).unwrap();
            std::fs::write(root.join(v).join(".flavor.info"), format!("Product Flavor!STRING:0\n{v}\n")).unwrap();
            std::fs::write(root.join(v).join("Wow.exe"), "").unwrap();
        }
        write_info(root, &versions.iter().map(|v| ("aa11", "enUS", *v)).collect::<Vec<_>>());
    }

    #[test]
    fn what_is_linked_to_another_place_is_not_deleted() {
        let d = tempfile::tempdir().unwrap();
        let (root, other) = (d.path().join("wow"), d.path().join("other"));
        wow(&other, &["wow", "wow_classic"]);
        wow(&root, &["wow", "wow_classic"]);
        let refused = |product: &str, why: &str| {
            let e = delete_files(&game(&root, product), false, &|| Ok(())).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
            assert!(other.join("wow/.flavor.info").exists() && other.join("Data/data").exists());
        };
        // A version's folder, also when it is the last one.
        for versions in [["wow", "wow_classic"].as_slice(), &["wow"]] {
            write_info(&root, &versions.iter().map(|v| ("aa11", "enUS", *v)).collect::<Vec<_>>());
            if versions.len() == 1 {
                std::fs::remove_dir_all(root.join("wow_classic")).unwrap();
            }
            std::fs::remove_dir_all(root.join("wow")).unwrap();
            std::os::unix::fs::symlink(other.join("wow"), root.join("wow")).unwrap();
            refused("wow", "is a link");
            std::fs::remove_file(root.join("wow")).unwrap();
            wow(&root, versions);
        }
        // The shared data, whole or a part of it.
        assert!(own_data(&root, &root.join("Data/data")).is_ok());
        for part in ["Data/data", "Data"] {
            std::fs::remove_dir_all(root.join(part)).unwrap();
            std::os::unix::fs::symlink(other.join(part), root.join(part)).unwrap();
            assert!(own_data(&root, &root.join("Data/data")).is_err(), "{part}");
            let _ = std::fs::remove_file(root.join("Data/data")).map(|()| std::fs::create_dir(root.join("Data/data")));
        }
        refused("wow", "is linked or mounted");
        std::os::unix::fs::symlink("/gone", root.join("olddata")).unwrap();
        std::fs::remove_file(root.join("Data")).unwrap();
        refused("wow", "olddata");
        std::fs::remove_file(root.join("olddata")).unwrap();
        std::os::unix::fs::symlink(other.join("Data"), root.join("Data")).unwrap();
        // The game's folder may be a link: it is what was set up.
        std::fs::remove_file(root.join("Data")).unwrap();
        wow(&root, &["wow"]);
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(delete_files(&game(&link, "wow"), false, &|| Ok(())).unwrap());
        assert!(!root.join("wow").exists() && !root.join("Data").exists());
    }

    #[test]
    fn mounts_below_a_folder_are_found() {
        let list = "29 1 0:26 / / rw,relatime shared:1 - btrfs /dev/sda rw\n\
            30 29 0:26 /@games /games/World\\040of\\040Warcraft rw - btrfs /dev/sda rw\n\
            31 30 0:26 /@shared/Data /games/World\\040of\\040Warcraft/Data rw shared:2 master:1 - btrfs /dev/sda rw\n\
            32 29 0:40 / /games/World\\040of\\040Warcraft\\0402 rw - ext4 /dev/sdb rw\n\
            33 29 0:41 / /odd\\134040/x rw - ext4 /dev/sdc rw\n";
        let below = |dir: &str| mounts_in(list, Path::new(dir)).into_iter().map(|m| m.to_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(below("/games/World of Warcraft"), ["/games/World of Warcraft/Data"], "not itself, nor one that is only named alike");
        assert!(below("/games/World of Warcraft/Data").is_empty() && below("/games/World").is_empty());
        assert_eq!(below("/odd\\040"), ["/odd\\040/x"]);
        assert_eq!(below("/").len(), 4);
        assert!(!mounts_below(Path::new("/")).unwrap().is_empty(), "the real list");
        assert!(not_mounted(Path::new("/"), Path::new("/proc")).is_err());
    }

    #[test]
    fn a_folder_that_holds_more_than_the_game_is_not_deleted() {
        let d = tempfile::tempdir().unwrap();
        let (home, games) = (d.path().join("home/me"), d.path().join("home/me/Games"));
        wow(&games, &["wow"]);
        std::fs::write(games.join("wow/.build.info"), "").unwrap();
        let refused = |root: &Path| only_the_game(root, Some(home.clone())).is_err();
        assert!(refused(Path::new("/")) && refused(&home) && refused(home.parent().unwrap()) && !refused(&games));
        assert!(only_the_game(Path::new("/"), None).is_err());
        // Another game below it, set up in the launcher or not.
        for other in ["Diablo IV", "blizzard/Diablo IV"] {
            std::fs::create_dir_all(games.join(other)).unwrap();
            std::fs::write(games.join(other).join(".build.info"), "").unwrap();
            assert!(refused(&games), "{other}");
            assert!(delete_files(&game(&games, "wow"), false, &|| Ok(())).is_err() && games.join("wow/.flavor.info").exists());
            std::fs::remove_file(games.join(other).join(".build.info")).unwrap();
        }
        // In a version's folder, also when only that goes.
        std::fs::remove_file(games.join("wow/.build.info")).unwrap();
        std::fs::create_dir(games.join("wow/d4")).unwrap();
        std::fs::write(games.join("wow/d4/.build.info"), "").unwrap();
        assert!(refused(&games));
        wow(&games, &["wow", "wow_classic"]);
        assert!(deletion(&game(&games, "wow")).is_err() && deletion(&game(&games, "wow_classic")).is_ok());
        // Further down it is found before anything goes, but not by the question.
        std::fs::remove_dir_all(games.join("wow/d4")).unwrap();
        for (versions, other) in [(["wow", "wow_classic"].as_slice(), "wow/a/b/c/Diablo IV"), (&["wow"], "Other/Blizzard/c/Diablo IV")] {
            wow(&games, versions);
            if versions.len() == 1 {
                std::fs::remove_dir_all(games.join("wow_classic")).unwrap_or_default();
            }
            std::fs::create_dir_all(games.join(other)).unwrap();
            std::fs::write(games.join(other).join(".build.info"), "").unwrap();
            assert!(deletion(&game(&games, "wow")).is_ok());
            let e = delete_files(&game(&games, "wow"), false, &|| Ok(())).unwrap_err().to_string();
            assert!(e.contains("another game") && e.contains(other), "{e}");
            assert!(games.join("wow/Wow.exe").exists() && Install::open(&games).unwrap().info.product("wow").is_some(), "{other}");
            std::fs::remove_dir_all(games.join(other.split('/').next().unwrap())).unwrap();
        }
        // A Wine prefix too, also one the launcher no longer knows. One far down is found before anything goes.
        for (prefix, asked) in [("drive_c", false), ("pfx-d4/drive_c", false), ("pfx-d4/pfx/drive_c", false), ("wow/pfx-d4/drive_c", false), ("Other/a/b/pfx-d4/pfx/drive_c", true)] {
            wow(&games, &["wow"]);
            std::fs::create_dir_all(games.join(prefix)).unwrap();
            assert_eq!(deletion(&game(&games, "wow")).is_ok(), asked, "{prefix}");
            let e = delete_files(&game(&games, "wow"), false, &|| Ok(())).unwrap_err().to_string();
            assert!(e.contains("a Wine prefix") && games.join("wow/Wow.exe").exists() && games.join(prefix).exists(), "{e}");
            std::fs::remove_dir_all(games.join(if prefix.starts_with("wow/") { "wow/pfx-d4" } else { prefix.split('/').next().unwrap() })).unwrap();
        }
        wow(&games, &["wow", "wow_classic"]);
        std::fs::create_dir(games.join("wow/d4")).unwrap();
        // One that is not listed keeps the shared data, which is said before.
        write_info(&games, &[("aa11", "enUS", "wow")]);
        assert_eq!(deletion(&game(&games, "wow_classic")).unwrap().waiting.len(), 0);
        std::fs::remove_dir_all(games.join("wow/d4")).unwrap();
        assert_eq!(deletion(&game(&games, "wow")).unwrap().waiting.len(), 1);
    }

    #[test]
    fn a_game_in_a_wine_prefix_is_found() {
        let d = tempfile::tempdir().unwrap();
        for new in ["windows/system32", "Program Files/Common Files", "Program Files (x86)/Steam/steamapps", "ProgramData/Microsoft", "users/steamuser/Documents", "openxr", "vrclient"] {
            std::fs::create_dir_all(d.path().join("pfx/drive_c").join(new)).unwrap();
        }
        assert!(!holds_program(d.path()) && !holds_program(&d.path().join("missing")));
        for dir in ["pfx/drive_c/users/me/a/b/c/d/e/Diablo IV", "drive_c/users/me/My Documents/Games/Blizzard/All of them/Diablo IV"] {
            let dir = d.path().join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            assert!(!holds_program(d.path()));
            std::fs::write(dir.join(".build.info"), "").unwrap();
            assert!(holds_program(d.path()), "{}", dir.display());
            std::fs::remove_file(dir.join(".build.info")).unwrap();
        }
        // A program that is not from Blizzard.
        for (dir, made) in [("pfx/drive_c/GOG Games", "GOG Games/Game"), ("pfx/drive_c/Program Files/GOG", "GOG"), ("drive_c/Program Files (x86)/Other", "Other/bin"), ("pfx/drive_c/Program Files (x86)/Steam/steamapps/common", "common/Game")] {
            let dir = d.path().join(dir);
            std::fs::create_dir_all(dir.with_file_name(made)).unwrap();
            assert!(holds_program(d.path()), "{}", dir.display());
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(!holds_program(d.path()), "{}", dir.display());
        }
        // What a link leads to stays anyway.
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join(".build.info"), "").unwrap();
        std::os::unix::fs::symlink(other.path(), d.path().join("drive_c/users/linked")).unwrap();
        assert!(!holds_program(d.path()));
    }

    #[test]
    fn an_interrupted_deletion_can_be_repeated() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("wow");
        // A folder that cannot be emptied stops it.
        let stuck = |dir: &Path, on: bool| {
            std::fs::create_dir_all(dir).unwrap();
            if on {
                std::fs::write(dir.join("f"), "").unwrap();
            }
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 })).unwrap();
        };
        // A version: the list no longer has it, its folder still says what it is.
        wow(&root, &["wow", "wow_classic"]);
        stuck(&root.join("wow/x"), true);
        if std::fs::remove_file(root.join("wow/x/f")).is_ok() {
            return; // root may do everything
        }
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).is_err());
        let inst = Install::open(&root).unwrap();
        assert!(inst.info.product("wow").is_none() && waiting(&inst) == ["wow"]);
        stuck(&root.join("wow/x"), false);
        assert!(!delete_files(&game(&root, "wow"), true, &|| Ok(())).unwrap());
        assert!(!root.join("wow").exists() && root.join("wow_classic").exists());
        // Without its program only the list tells that it is there.
        wow(&root, &["wow", "wow_classic"]);
        std::fs::remove_file(root.join("wow/Wow.exe")).unwrap();
        stuck(&root.join("wow/x"), true);
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).is_err() && Install::open(&root).unwrap().has("wow"));
        stuck(&root.join("wow/x"), false);
        assert!(!delete_files(&game(&root, "wow"), true, &|| Ok(())).unwrap());
        assert!(!root.join("wow").exists() && !Install::open(&root).unwrap().has("wow"));

        // One that may not even be opened stops it before anything is gone; a drive's own folder does not.
        std::fs::create_dir(root.join("lost+found")).unwrap();
        for (name, refused) in [("closed", true), ("lost+found", false)] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(deletion(&game(&root, "wow_classic")).is_err(), refused, "{name}");
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir(root.join("closed"));
        }

        // Nor does it take a version for gone whose mark cannot be read.
        wow(&root, &["wow", "wow_classic"]);
        let mark = root.join("wow/.flavor.info");
        std::fs::set_permissions(&mark, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(deletion(&game(&root, "wow_classic")).unwrap_err().to_string().contains("cannot be read"));
        // One that says nothing is the same, also for the data the versions share.
        std::fs::remove_file(&mark).unwrap();
        write_info(&root, &[("aa11", "enUS", "wow_classic")]);
        for broken in [b"".as_slice(), b"Product Flavor!STRING:0\n", b"Product Flavor!STRING:0\n \n", b"\xff\n\xff\n"] {
            std::fs::write(&mark, broken).unwrap();
            for e in [installed(&Install::open(&root).unwrap(), &[]).unwrap_err(), deletion(&game(&root, "wow_classic")).unwrap_err()] {
                assert!(e.to_string().contains("wow/.flavor.info"), "{e}");
            }
        }
        std::fs::remove_dir_all(root.join("wow")).unwrap();
        assert!(installed(&Install::open(&root).unwrap(), &[]).is_ok());

        // Everything: what names the game is there until the end.
        stuck(&root.join("a"), true);
        std::fs::write(root.join(".product.db"), "").unwrap();
        assert!(delete_files(&game(&root, "wow_classic"), true, &|| Ok(())).is_err());
        assert!([".product.db", ".build.info", "wow_classic/.flavor.info"].iter().all(|f| root.join(f).exists()));
        stuck(&root.join("a"), false);
        assert!(delete_files(&game(&root, "wow_classic"), true, &|| Ok(())).unwrap());
        assert_eq!(list(&root).unwrap(), [root.join("lost+found")]);
        // The list goes after the program, and what says whose empty cell it is comes last.
        wow(&root, &["wow"]);
        std::fs::create_dir(root.join(".product.db")).unwrap();
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).is_err() && !root.join("wow").exists() && !root.join(".build.info").exists());
        std::fs::remove_dir(root.join(".product.db")).unwrap();
        // Also one that is not listed.
        wow(&root, &["wow"]);
        write_info(&root, &[]);
        stuck(&root.join("a"), true);
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).is_err() && Install::open(&root).unwrap().has("wow"));
        stuck(&root.join("a"), false);
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).unwrap());
        std::fs::remove_dir(root.join("lost+found")).unwrap();
        wow(&root, &["wow"]);
        assert!(delete_files(&game(&root, "wow"), true, &|| Ok(())).unwrap() && !root.exists());
    }

    #[test]
    fn a_deleted_version_leaves_the_others_and_the_players_own_files() {
        let d = tempfile::tempdir().unwrap();
        let (root, outside) = (d.path().join("wow"), d.path().join("outside"));
        let write = |path: &str| {
            let p = root.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, path).unwrap();
        };
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("addon.lua"), "x").unwrap();
        for (dir, product) in [("_retail_", "wow"), ("_classic_", "wow_classic")] {
            for f in ["Wow.exe", "WTF/Config.wtf", "interface/AddOns/a.toc", "Logs/x.log"] {
                write(&format!("{dir}/{f}"));
            }
            std::fs::write(root.join(dir).join(".flavor.info"), format!("Product Flavor!STRING:0\n{product}\n")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join(dir).join("linked")).unwrap();
        }
        write("Data/data/data.000");
        let has = |path: &str| root.join(path).exists();
        let game = |product: &str| game(&root, product);
        let delete = |product: &str, keep| delete_files(&game(product), keep, &|| Ok(()));

        // Not the last one: its folder only.
        write_info(&root, &[("aa11", "enUS", "wow"), ("bb22", "enUS", "wow_classic")]);
        // Stopped before it begins, nothing is gone, its place in the list included.
        assert!(delete_files(&game("wow_classic"), true, &|| Err(std::io::Error::other("cancelled"))).is_err());
        assert!(Install::open(&root).unwrap().info.product("wow_classic").is_some() && has("_classic_/Wow.exe"));
        // A program that was set up, or that a link leads to, may be somebody else's.
        std::fs::write(outside.join("Other.exe"), "").unwrap();
        for exe in [outside.join("Other.exe").to_str().unwrap(), "linked/Other.exe", "../../outside/Other.exe"] {
            write("_ptr_/WTF/Config.wtf");
            std::fs::write(root.join("_ptr_/.flavor.info"), "Product Flavor!STRING:0\nwowt\n").unwrap();
            std::os::unix::fs::symlink(&outside, root.join("_ptr_/linked")).unwrap();
            write_info(&root, &[("aa11", "enUS", "wow"), ("bb22", "enUS", "wow_classic"), ("cc33", "enUS", "wowt")]);
            delete_files(&Game { exe: Some(exe.into()), ..game("wowt") }, false, &|| Ok(())).unwrap();
            assert!(outside.join("Other.exe").exists() && !has("_ptr_"), "{exe}");
        }
        write("_classic_/WTF.bak/Config.wtf");
        // Names nobody can know to be the player's are shown before they go.
        write("_classic_/WTF2/Config.wtf");
        write("_classic_/Backup/WTF/Config.wtf");
        let what = deletion(&game("wow_classic")).unwrap();
        assert_eq!((what.last, what.dir, what.personal.len(), what.entries.len()), (false, root.join("_classic_"), 3, 0));
        assert_eq!(what.inside, [".flavor.info", "Backup", "Logs", "WTF2", "linked", "Wow.exe"]);
        assert!(!delete("wow_classic", true).unwrap(), "the shared data is left to do");
        assert!(has("_classic_/WTF/Config.wtf") && has("_classic_/WTF.bak/Config.wtf") && has("_classic_/interface/AddOns/a.toc"));
        assert!(!has("_classic_/Wow.exe") && !has("_classic_/Logs") && !has("_classic_/.flavor.info") && !has("_classic_/linked"));
        assert!(has("_retail_/Wow.exe") && has("Data/data/data.000"));
        assert_eq!(Install::open(&root).unwrap().info.rows.iter().map(|r| r.product.as_str()).collect::<Vec<_>>(), ["wow"]);
        assert!(deletion(&game("wow_classic")).is_err(), "it is not installed any more");
        assert!(!delete("wow_classic", true).unwrap(), "done again after a stop, it goes on with the data");

        // One waiting for an update is not in the list: it can be deleted, and is not taken for data nobody needs.
        write("_beta_/WowB.exe");
        std::fs::write(root.join("_beta_/.flavor.info"), "Product Flavor!STRING:0\nwow_beta\n").unwrap();
        let inst = Install::open(&root).unwrap();
        assert_eq!(waiting(&inst), ["wow_beta"]);
        assert!(installed(&inst, &[]).unwrap_err().to_string().contains("Beta"));
        assert!(installed(&inst, &["wow_beta".into()]).is_ok(), "its install was cancelled");
        // One without a program is nothing to update. Its data is not taken unnamed either.
        write("_xptr_/Data.txt");
        std::fs::write(root.join("_xptr_/.flavor.info"), "Product Flavor!STRING:0\nwowxptr\n").unwrap();
        assert_eq!(leftovers(&root), ["wowxptr"]);
        assert!(installed(&Install::open(&root).unwrap(), &["wow_beta".into()]).is_err());
        assert_eq!(deletion(&game("wow")).unwrap().waiting.len(), 2);
        std::fs::remove_dir_all(root.join("_xptr_")).unwrap();
        assert!(!deletion(&game("wow")).unwrap().last);
        let what = deletion(&game("wow_beta")).unwrap();
        assert_eq!((what.last, what.dir), (false, root.join("_beta_")));
        assert!(!delete("wow_beta", true).unwrap());
        assert!(!has("_beta_") && has("_retail_/Wow.exe") && waiting(&Install::open(&root).unwrap()).is_empty());

        // The last one, without keeping: what was kept of the other version stays all the same.
        // What somebody put next to the game is named before it goes; what stays is not.
        write("thesis.odt");
        let what = deletion(&game("wow")).unwrap();
        assert!(what.last);
        assert_eq!(what.entries, [".build.info", "Data", "_retail_", "thesis.odt"]);
        assert_eq!(what.inside, ["_retail_/.flavor.info", "_retail_/Logs", "_retail_/linked", "_retail_/Wow.exe"]);
        assert!(delete("wow", false).unwrap());
        assert!(!has("_retail_") && !has("Data") && !has(".build.info") && has("_classic_/WTF/Config.wtf"));
        assert!(outside.join("addon.lua").exists());

        // With a program of the user's own set up, the game's is still what says that it is there: it goes last.
        for f in ["a", "Wow.exe", "Mine.exe", "z"] {
            write(&format!("_retail_/{f}"));
        }
        std::fs::write(root.join("_retail_/.flavor.info"), "Product Flavor!STRING:0\nwow\n").unwrap();
        write_info(&root, &[("aa11", "enUS", "wow")]);
        let there = || if has("_retail_/Wow.exe") { Ok(()) } else { Err(std::io::Error::other("gone too early")) };
        delete_files(&Game { exe: Some("Mine.exe".into()), ..game("wow") }, false, &there).unwrap();
        assert!(!has("_retail_"));

        // Nothing kept: the folder goes too. A game without folders of its versions is the same.
        std::fs::remove_dir_all(&root).unwrap();
        write("Maps/mine.map");
        write("Game.exe");
        write_info(&root, &[("aa11", "enUS", "s2")]);
        delete("s2", true).unwrap();
        assert!(has("Maps/mine.map") && !has("Game.exe"));
        write_info(&root, &[("aa11", "enUS", "s2")]);
        delete("s2", false).unwrap();
        assert!(!root.exists());

        // Files that can be the other version's are not touched.
        write("Game.exe");
        write_info(&root, &[("aa11", "enUS", "fenris"), ("bb22", "enUS", "fenrisb")]);
        assert!(delete("fenris", false).is_err() && has("Game.exe"));
    }

    #[tokio::test]
    async fn a_deletion_tells_what_went_and_what_is_left() {
        let d = tempfile::tempdir().unwrap();
        let (root, outside) = (d.path().join("sc2"), d.path().join("outside"));
        for (file, mib) in [("sc2/Maps/mine.map", 1), ("sc2/Support/Game.exe", 3), ("outside/other", 1)] {
            let p = d.path().join(file);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![1; mib << 20]).unwrap();
        }
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        write_info(&root, &[("aa11", "enUS", "s2")]);
        let said = std::sync::Mutex::new(String::new());
        let rep = |e: Event| {
            if let Event::Log(line) = e {
                *said.lock().unwrap() += &line;
            }
        };
        let (off, on) = (AtomicBool::new(false), AtomicBool::new(true));
        let asked = deletion(&game(&root, "s2")).unwrap().named(true);
        assert_eq!(asked, [".build.info", "Support", "linked"]);
        // More would go than was asked about, another version is only partly there, or somebody else works there.
        assert!(delete_version(&game(&root, "s2"), true, false, &asked, true, &off, &rep).await.unwrap_err().to_string().contains("the only version left"));
        assert!(delete_version(&game(&root, "s2"), true, true, &asked, false, &off, &rep).await.unwrap_err().to_string().contains("unfinished download"));
        // Nor does anything go that came after the question.
        std::fs::write(root.join("thesis.odt"), "").unwrap();
        for (keep, new) in [(true, "thesis.odt"), (false, "Maps")] {
            assert!(delete_version(&game(&root, "s2"), keep, true, &asked, true, &off, &rep).await.unwrap_err().to_string().starts_with(new));
            std::fs::remove_file(root.join("thesis.odt")).unwrap_or_default();
        }
        // A second handle, as a program being started has for a moment, does not keep the lock.
        let lock = lock_folder(&root).unwrap();
        let started = lock.0.try_clone().unwrap();
        drop(lock);
        let other = lock_folder(&root).unwrap();
        drop(started);
        assert!(delete_version(&game(&root, "s2"), true, true, &asked, true, &off, &rep).await.unwrap_err().to_string().contains("is working in"));
        drop(other);
        assert_eq!(delete_version(&game(&root, "s2"), true, true, &asked, true, &on, &rep).await.unwrap_err().to_string(), "cancelled");
        assert!(root.join("Support/Game.exe").exists() && root.join(".build.info").exists());
        said.lock().unwrap().clear();
        delete_version(&game(&root, "s2"), true, true, &asked, true, &off, &rep).await.unwrap();
        assert_eq!(*said.lock().unwrap(), format!("3.0 MiB deleted in {}; still there: Maps", root.display()));
    }

    #[test]
    fn files_the_new_build_dropped_are_deleted_unless_changed() {
        let d = tempfile::tempdir().unwrap();
        let list = |names: [&str; 3]| {
            let entries: Vec<u8> = names.iter().flat_map(|n| [n.as_bytes(), b"\0", Md5::digest(n).as_slice(), &[0; 4]].concat()).collect();
            InstallManifest::parse(&[b"IN\x01\x10\0\x02\0\0\0\x03".as_slice(), &tags(), &entries].concat()).unwrap()
        };
        let path = |name: &str| d.path().join(name.replace('\\', "/"));
        let write = |name: &str, content: &str| {
            std::fs::create_dir_all(path(name).parent().unwrap()).unwrap();
            std::fs::write(path(name), content).unwrap();
        };
        let (old, new) = (list(["en.txt", "de\\voice\\de.txt", "Game.exe"]), list(["en.txt", "de\\voice\\de.txt", "game.EXE"]));
        for e in &old.entries {
            write(&e.name, &e.name);
        }
        write("mine.txt", "mine");
        let inst = write_info(d.path(), &[("aa11", "enUS deDE", "fenris")]);

        remove_files(&inst, "fenris", &old, &new, "enUS deDE").unwrap();
        assert!(old.entries.iter().all(|e| path(&e.name).exists()));

        // Unticked: nobody was asked about its files, so they stay.
        remove_files(&inst, "fenris", &old, &new, "enUS").unwrap();
        assert!(path("de\\voice\\de.txt").exists());

        let new = list(["other.txt", "other_de.txt", "game.EXE"]);
        write("en.txt", "changed");
        remove_files(&inst, "fenris", &old, &new, "enUS deDE").unwrap();
        assert!(!path("de").exists());
        assert!(["en.txt", "Game.exe", "mine.txt"].iter().all(|n| path(n).exists()));

        // A folder that is a link leads to somebody else's files.
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir(elsewhere.path().join("voice")).unwrap();
        std::fs::write(elsewhere.path().join("voice/de.txt"), "de\\voice\\de.txt").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), path("de")).unwrap();
        remove_files(&inst, "fenris", &old, &new, "enUS deDE").unwrap();
        assert!(path("de\\voice\\de.txt").exists());

        // The files can be the other version's.
        let two = write_info(d.path(), &[("aa11", "enUS deDE", "fenris"), ("bb22", "enUS", "fenrisb")]);
        write("en.txt", "en.txt");
        remove_files(&two, "fenris", &old, &new, "enUS deDE").unwrap();
        assert!(path("en.txt").exists());
    }
}
