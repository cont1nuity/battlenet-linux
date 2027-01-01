//! Update flow: diff the remote build against local CASC storage, fetch what is missing, commit.
use crate::cleanup;
use crate::config::Game;
use crate::install::Install;
use crate::select::Wanted;
use crate::throttle::RateLimiter;
use anyhow::{Context, Result, bail};
use bnet_casc::Storage;
use bnet_ngdp::buildinfo::{BuildInfoRow, tag_groups};
use bnet_ngdp::cdn::{CdnClient, Kind};
use bnet_ngdp::patch::{CdnEntry, PatchClient, VersionEntry};
use bnet_tact::archive_index::ArchiveIndex;
use bnet_tact::blte::{self, KeyRing};
use bnet_tact::config::{BuildConfig, CdnConfig};
use bnet_tact::download::DownloadManifest;
use bnet_tact::encoding::EncodingFile;
use bnet_tact::install::{InstallEntry, InstallManifest};
use bnet_tact::{Key, hex_key};
use futures_util::{StreamExt, stream};
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub struct Options {
    pub dry_run: bool,
    pub force: bool,
    pub concurrency: usize,
    /// Set to abort before the index is committed; already appended data stays unreferenced.
    pub cancel: Arc<AtomicBool>,
    /// Shared throttle; the GUI changes its rate while the update runs.
    pub limiter: Arc<RateLimiter>,
}

impl Options {
    /// A copy that shares the cancel flag and limiter.
    pub fn clone_shallow(&self) -> Options {
        Options { dry_run: self.dry_run, force: self.force, concurrency: self.concurrency, cancel: self.cancel.clone(), limiter: self.limiter.clone() }
    }
}

pub enum Event {
    Log(String),
    /// Names in the install folder that are about to be made.
    New(Vec<String>),
    /// `done`/`total` count blobs (or archives while indexing); the byte fields are 0 while indexing.
    Progress { done: usize, total: usize, bytes_done: u64, bytes_total: u64, flow: Flow },
}

/// What a download moves, for its speeds and the time it still takes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flow {
    /// Bytes that arrived from the network, unfinished pieces included.
    pub received: u64,
    /// Bytes checked and written to the disk, and the time that took.
    pub written: u64,
    pub writing: Duration,
    /// Bytes of the files that are written once everything is downloaded.
    pub files_left: u64,
}

pub type Reporter<'a> = &'a (dyn Fn(Event) + Send + Sync);

/// Reporter that prints to stderr, for the CLI.
pub fn stderr_reporter(e: Event) {
    static LAST: AtomicUsize = AtomicUsize::new(101);
    match e {
        Event::Log(m) => eprintln!("{m}"),
        // Download progress in steps of ten percent.
        Event::Progress { bytes_done, bytes_total, .. } if bytes_total > 0 => {
            let pct = (bytes_done.min(bytes_total) * 100 / bytes_total) as usize / 10 * 10;
            if LAST.swap(pct, Ordering::Relaxed) != pct {
                eprintln!("downloaded {pct}% ({:.0} of {:.0} MiB)", bytes_done as f64 / 1048576.0, bytes_total as f64 / 1048576.0);
            }
        }
        Event::Progress { .. } | Event::New(_) => {}
    }
}

/// Reports which of `paths`, about to be written, bring something new into the folder `root`.
pub(crate) fn report_new<'a>(root: &Path, paths: impl Iterator<Item = &'a PathBuf>, rep: Reporter<'_>) {
    let top = |p: &'a PathBuf| Some(p.strip_prefix(root).ok()?.components().next()?.as_os_str().to_string_lossy().into_owned());
    let names: std::collections::BTreeSet<String> = paths.filter_map(top).filter(|n| root.join(n).symlink_metadata().is_err()).collect();
    if !names.is_empty() {
        rep(Event::New(names.into_iter().collect()));
    }
}

pub(crate) fn check_cancel(opts: &Options) -> Result<()> {
    if opts.cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(())
}

pub struct Status {
    pub local_version: String,
    pub remote_version: String,
    pub up_to_date: bool,
}

pub async fn remote_version(region: &str, product: &str) -> Result<VersionEntry> {
    let rows = PatchClient::new().versions(region, product).await?;
    rows.into_iter().next().with_context(|| format!("no version for {product} in {region}"))
}

/// The newest build, with nothing left of what Modify Install asked for.
fn is_current(row: &BuildInfoRow, remote: &VersionEntry, game: &Game) -> bool {
    row.build_key == remote.build_config && row.cdn_key == remote.cdn_config && game.modify.as_ref().is_none_or(|t| *t == row.tags)
}

pub async fn status(inst: &Install, game: &Game) -> Result<Status> {
    let row = inst.row(&game.product)?;
    let remote = remote_version(&game.region, &game.product).await?;
    Ok(Status {
        local_version: row.version.clone(),
        remote_version: remote.versions_name.clone(),
        up_to_date: is_current(row, &remote, game),
    })
}

/// The files the game has outside its storage. Every install and update ends with writing them, so a list that cannot be
/// used has to stop it before the download.
pub(crate) async fn install_manifest(cdn: &CdnClient, bc: &BuildConfig, keys: &KeyRing) -> Result<InstallManifest> {
    let key = bc.install.1.context("build config has no install ekey")?;
    let man = InstallManifest::parse(&fetch_manifest(cdn, &key, keys, None).await?)?;
    if man.entries.is_empty() {
        // Avowed and Sea of Thieves name their files in a `build-file-db` instead.
        bail!("this launcher cannot read this game's list of files yet");
    }
    Ok(man)
}

pub(crate) fn manifest_tag_list(tags: &[bnet_tact::download::Tag]) -> Vec<(String, u16)> {
    tags.iter().map(|t| (t.name.clone(), t.kind)).collect()
}

/// The keys for the encrypted parts of a build. Only few games need them, so a ring that cannot be had is an empty one:
/// what is encrypted then says which key it lacks.
pub(crate) async fn fetch_keys(cdn: &CdnClient, v: &VersionEntry) -> KeyRing {
    let Some(hash) = &v.key_ring else { return KeyRing::new() };
    cdn.fetch_config(hash).await.map(|t| blte::parse_key_ring(&t)).unwrap_or_default()
}

/// `storage` is the game's own, if there is one: it keeps the manifests of the builds it has.
pub(crate) async fn fetch_manifest(cdn: &CdnClient, ekey: &Key, keys: &KeyRing, storage: Option<&Storage>) -> Result<Vec<u8>> {
    if let Some(kept) = storage.and_then(|s| stored_manifest(s, ekey, keys)) {
        return Ok(kept);
    }
    Ok(decode_manifest(&cdn.fetch(Kind::Data, &hex_key(ekey), false).await?, ekey, keys)?)
}

/// A manifest as the game has it, unless it is missing or damaged.
pub(crate) fn stored_manifest(storage: &Storage, ekey: &Key, keys: &KeyRing) -> Option<Vec<u8>> {
    decode_manifest(&storage.read_blob(ekey).ok()?, ekey, keys).ok()
}

fn decode_manifest(raw: &[u8], ekey: &Key, keys: &KeyRing) -> Result<Vec<u8>, bnet_tact::Error> {
    blte::verify_ekey(raw, ekey)?;
    blte::decode_with(raw, keys)
}

enum Loc {
    Archive { archive: Key, offset: u32, size: u32 },
    Loose,
}

struct Plan {
    missing: HashMap<Key, u64>,
    locs: HashMap<Key, Loc>,
    selected: usize,
}

/// Ekeys that live in CASC but are not in the download manifest (manifests, patch, TVFS).
fn meta_keys(bc: &BuildConfig) -> Vec<Key> {
    let mut keys = vec![bc.encoding.1];
    keys.extend(bc.install.1);
    keys.extend(bc.download.1);
    keys.extend(bc.patch);
    for n in 1.. {
        let v = bc.raw.get_list(&format!("vfs-{n}"));
        match v.get(1).and_then(|h| bnet_tact::parse_hex_key(h).ok()) {
            Some(k) => keys.push(k),
            None => break,
        }
    }
    keys
}

async fn load_index(cdn: &CdnClient, cache: &Path, archive: &Key, limiter: &RateLimiter) -> Result<ArchiveIndex> {
    let name = hex_key(archive);
    let path = cache.join(format!("{name}.index"));
    if let Some(idx) = std::fs::read(&path).ok().and_then(|b| ArchiveIndex::parse(&b).ok()) {
        return Ok(idx);
    }
    // Index files are a few hundred KiB; the real size is not known before the request.
    limiter.acquire(192 * 1024).await;
    let bytes = cdn.fetch(Kind::Data, &name, true).await?;
    let idx = ArchiveIndex::parse(&bytes).with_context(|| format!("archive index {name}"))?;
    std::fs::create_dir_all(cache)?;
    std::fs::write(&path, &bytes)?;
    Ok(idx)
}

async fn locate(cache: &Path, cdn: &CdnClient, cc: &CdnConfig, missing: &HashMap<Key, u64>, opts: &Options, rep: Reporter<'_>) -> Result<HashMap<Key, Loc>> {
    let mut locs = HashMap::new();
    let mut s = stream::iter(cc.archives.iter())
        .map(|a| {
            async move { load_index(cdn, cache, a, &opts.limiter).await.map(|i| (*a, i)) }
        })
        .buffer_unordered(opts.concurrency);
    let mut n = 0usize;
    while let Some(r) = s.next().await {
        check_cancel(opts)?;
        let (archive, idx) = r?;
        for e in &idx.entries {
            if missing.contains_key(&e.ekey) {
                locs.entry(e.ekey).or_insert(Loc::Archive { archive, offset: e.offset, size: e.size });
            }
        }
        n += 1;
        rep(Event::Progress { done: n, total: cc.archives.len(), bytes_done: 0, bytes_total: 0, flow: Flow::default() });
        if n.is_multiple_of(200) {
            rep(Event::Log(format!("indexed {n}/{} archives, {} of {} located", cc.archives.len(), locs.len(), missing.len())));
        }
    }
    for k in missing.keys() {
        locs.entry(*k).or_insert(Loc::Loose);
    }
    Ok(locs)
}

struct Part {
    ekey: Key,
    rel: usize,
    len: usize,
}

struct Job {
    archive: Key,
    start: u64,
    len: u64,
    parts: Vec<Part>,
}

const GAP: u64 = 64 * 1024;
const MAX_JOB: u64 = 16 * 1024 * 1024;

fn build_jobs(locs: &HashMap<Key, Loc>) -> (Vec<Job>, Vec<Key>) {
    let mut by_archive: HashMap<Key, Vec<(u32, u32, Key)>> = HashMap::new();
    let mut loose = Vec::new();
    for (k, l) in locs {
        match l {
            Loc::Archive { archive, offset, size } => by_archive.entry(*archive).or_default().push((*offset, *size, *k)),
            Loc::Loose => loose.push(*k),
        }
    }
    let mut jobs = Vec::new();
    for (archive, mut v) in by_archive {
        v.sort_unstable();
        let mut cur: Option<Job> = None;
        for (off, size, k) in v {
            let (off, size) = (u64::from(off), u64::from(size));
            if let Some(j) = &mut cur {
                let end = j.start + j.len;
                if off >= end && off - end <= GAP && off + size - j.start <= MAX_JOB {
                    j.parts.push(Part { ekey: k, rel: (off - j.start) as usize, len: size as usize });
                    j.len = off + size - j.start;
                    continue;
                }
                jobs.push(cur.take().unwrap());
            }
            cur = Some(Job { archive, start: off, len: size, parts: vec![Part { ekey: k, rel: 0, len: size as usize }] });
        }
        jobs.extend(cur);
    }
    (jobs, loose)
}

/// What of a build with the tags of `row` is not in the storage, with its size, and how many pieces that build has.
async fn missing(cdn: &CdnClient, (bc, keys): (&BuildConfig, &KeyRing), row: &BuildInfoRow, storage: &Storage) -> Result<(HashMap<Key, u64>, usize)> {
    let dl_key = bc.download.1.context("build config has no download ekey")?;
    let dl = DownloadManifest::parse(&fetch_manifest(cdn, &dl_key, keys, Some(storage)).await?)?;
    let tags = manifest_tag_list(&dl.tags);
    let wanted = Wanted::new(&tags, &tag_groups(&row.tags));
    let mut missing: HashMap<Key, u64> = HashMap::new();
    let mut selected = 0usize;
    for e in &dl.entries {
        if wanted.accepts(|t| dl.entry_has_tag(e, t)) {
            selected += 1;
            if !storage.contains(&e.ekey) {
                missing.insert(e.ekey, e.size);
            }
        }
    }
    for k in meta_keys(bc) {
        selected += 1;
        if !storage.contains(&k) {
            missing.insert(k, 0);
        }
    }
    Ok((missing, selected))
}

async fn plan(root: &Path, cdn: &CdnClient, (bc, cc, keys): (&BuildConfig, &CdnConfig, &KeyRing), row: &BuildInfoRow, storage: &Storage, opts: &Options, rep: Reporter<'_>) -> Result<Plan> {
    rep(Event::Log("reading download manifest".into()));
    let (mut missing, mut selected) = missing(cdn, (bc, keys), row, storage).await?;
    rep(Event::Log(format!("{selected} blobs in build, {} missing locally", missing.len())));
    let mut locs = if missing.is_empty() { HashMap::new() } else { locate(&root.join("indices"), cdn, cc, &missing, opts, rep).await? };
    // Some builds keep the patch manifest only under /patch/, not in an archive or as loose data; it is not needed to run.
    if let Some(p) = bc.patch.filter(|p| matches!(locs.get(p), Some(Loc::Loose))) {
        missing.remove(&p);
        locs.remove(&p);
        selected -= 1;
    }
    Ok(Plan { missing, locs, selected })
}

/// Roughly how much is downloaded before the index is committed.
const BATCH_BYTES: u64 = 768 * 1024 * 1024;

enum Work {
    Range(Job),
    Loose(Key),
}

enum Fetched {
    Range(Job, bytes::Bytes),
    Loose(Key, bytes::Bytes),
}

struct Prog {
    done: usize,
    bytes_done: u64,
    total: usize,
    bytes_total: u64,
    flow: Flow,
}

impl Prog {
    fn new(plan: &Plan) -> Prog {
        let size = |(k, l): (&Key, &Loc)| match l {
            Loc::Archive { size, .. } => u64::from(*size),
            Loc::Loose => plan.missing.get(k).copied().unwrap_or(0),
        };
        Prog { done: 0, bytes_done: 0, total: plan.missing.len(), bytes_total: plan.locs.iter().map(size).sum(), flow: Flow::default() }
    }

    fn report(&self, cdn: &CdnClient, rep: Reporter<'_>) {
        let flow = Flow { received: cdn.received(), ..self.flow };
        rep(Event::Progress { done: self.done, total: self.total, bytes_done: self.bytes_done.min(self.bytes_total), bytes_total: self.bytes_total, flow });
    }
}

async fn fetch_work(w: Work, cdn: &CdnClient, missing: &HashMap<Key, u64>, opts: &Options) -> Result<Fetched> {
    match w {
        Work::Range(job) => {
            opts.limiter.acquire(job.len).await;
            let data = cdn.fetch_range(Kind::Data, &hex_key(&job.archive), job.start, job.len).await?;
            Ok(Fetched::Range(job, data))
        }
        Work::Loose(k) => {
            opts.limiter.acquire(missing.get(&k).copied().unwrap_or(0)).await;
            let blob = cdn.fetch(Kind::Data, &hex_key(&k), false).await?;
            Ok(Fetched::Loose(k, blob))
        }
    }
}

/// Pieces of up to `MAX_JOB` that wait to be stored, besides those a download still holds.
const STORE_QUEUE: usize = 8;

/// Downloads what the plan misses and hands every blob, checked, to `store`, which returns how many bytes it wrote. It
/// stores on a thread of its own, so the downloads go on meanwhile; what has arrived is stored even after a cancel or an
/// error. Needs tokio's multi-threaded runtime.
async fn fetch_all(cdn: &CdnClient, plan: &Plan, opts: &Options, prog: &mut Prog, rep: Reporter<'_>, mut store: impl FnMut(&Key, &[u8]) -> Result<u64> + Send) -> Result<()> {
    let (jobs, loose) = build_jobs(&plan.locs);
    let works = jobs.into_iter().map(Work::Range).chain(loose.into_iter().map(Work::Loose));
    let (tx, mut rx) = tokio::sync::mpsc::channel(STORE_QUEUE);
    let shared = Mutex::new(prog);
    let prog = &shared;
    let download = async move {
        let tx = &tx;
        let fetch = |w| async move { tx.send(fetch_work(w, cdn, &plan.missing, opts).await?).await.ok().context("nothing more can be stored") };
        let mut s = stream::iter(works).map(fetch).buffer_unordered(opts.concurrency);
        // Pieces take a while to finish, so the figures also go out between them.
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            check_cancel(opts)?;
            tokio::select! {
                r = s.next() => match r {
                    Some(sent) => sent?,
                    None => return Ok(()),
                },
                _ = tick.tick() => prog.lock().unwrap().report(cdn, rep),
            }
        }
    };
    let write = move || -> Result<()> {
        while let Some(fetched) = rx.blocking_recv() {
            let started = Instant::now();
            let mut put = |ekey: &Key, blob: &[u8]| -> Result<()> {
                blte::verify_ekey(blob, ekey).with_context(|| format!("blob {}", hex_key(ekey)))?;
                let written = store(ekey, blob)?;
                let mut prog = prog.lock().unwrap();
                prog.flow.written += written;
                prog.done += 1;
                prog.bytes_done += blob.len() as u64;
                Ok(())
            };
            match fetched {
                Fetched::Range(job, data) => {
                    for p in &job.parts {
                        put(&p.ekey, data.get(p.rel..p.rel + p.len).context("short range response")?)?;
                    }
                }
                Fetched::Loose(k, blob) => put(&k, &blob)?,
            }
            let mut prog = prog.lock().unwrap();
            prog.flow.writing += started.elapsed();
            prog.report(cdn, rep);
        }
        Ok(())
    };
    tokio::task::block_in_place(|| {
        std::thread::scope(|s| {
            let writer = s.spawn(write);
            let downloaded = tokio::runtime::Handle::current().block_on(download);
            // Its error is the reason when the download could not go on.
            writer.join().unwrap_or_else(|p| std::panic::resume_unwind(p))?;
            downloaded
        })
    })
}

/// A folder nobody else works in, until it is dropped.
pub struct FolderLock(pub(crate) std::fs::File);

impl Drop for FolderLock {
    fn drop(&mut self) {
        // Closing is not enough: a program being started at this moment has the file open too, and with it the lock.
        let _ = self.0.unlock();
    }
}

/// Keeps other launchers and `bnet-client` runs from writing in the game folder `root` until what it gives is dropped.
pub fn lock_folder(root: &Path) -> Result<FolderLock> {
    let dir = std::fs::File::open(root).with_context(|| format!("opening the game folder {}", root.display()))?;
    let start = Instant::now();
    // Not every file system can lock.
    while let Err(std::fs::TryLockError::WouldBlock) = dir.try_lock() {
        // `relist` only takes a moment.
        if start.elapsed() > Duration::from_secs(5) {
            bail!("another launcher or bnet-client is working in {}, wait until it is done", root.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(FolderLock(dir))
}

pub async fn update(inst: &Install, game: &Game, opts: &Options, rep: Reporter<'_>) -> Result<()> {
    let mut row = inst.row(&game.product)?.clone();
    let remote = remote_version(&game.region, &game.product).await?;
    let up_to_date = is_current(&row, &remote, game);
    if let Some(tags) = &game.modify {
        row.tags = tags.clone();
    }
    rep(Event::Log(format!("{}: local {} remote {}", game.product, row.version, remote.versions_name)));
    if up_to_date && !opts.force {
        rep(Event::Log("already up to date".into()));
        return Ok(());
    }
    if !opts.dry_run && game_running(&inst.root) {
        bail!("the game is running, close it first");
    }
    let _lock = if opts.dry_run { None } else { Some(lock_folder(&inst.root)?) };
    let cdns = PatchClient::new().cdns(&game.region, &game.product).await?;
    let entry = cdns.iter().find(|c| c.name == game.region).or(cdns.first()).context("no CDN entry")?;
    let cdn = CdnClient::from_entry(entry);
    let info = installed_info(&cdn, entry, &remote).await?;
    let root = inst.root.join(&info.storage);
    let data = root.join("data");
    if info.containerless && !data.join("shmem").is_file() {
        let remote = crate::fresh::fetch_remote(&game.region, &game.product).await?;
        let files = install_files(&inst.root, &remote, &tag_groups(&row.tags), opts, rep).await?;
        if !opts.dry_run {
            let old = async { install_manifest(&remote.cdn, &BuildConfig::parse(&remote.cdn.fetch_config(&row.build_key).await?)?, &remote.keys).await };
            if !row.build_key.is_empty() && let Ok(old) = old.await {
                cleanup::remove_files(inst, &game.product, &old, &files, &row.tags)?;
            }
            rewrite_build_info(inst, game, &root, &remote.version, &remote.cdn_entry)?;
            rep(Event::Log(format!("updated to {}", remote.version.versions_name)));
        }
        return Ok(());
    }
    let bc_text = cdn.fetch_config(&remote.build_config).await?;
    let cc_text = cdn.fetch_config(&remote.cdn_config).await?;
    let bc = BuildConfig::parse(&bc_text)?;
    let cc = CdnConfig::parse(&cc_text)?;

    let keys = fetch_keys(&cdn, &remote).await;
    let files = install_manifest(&cdn, &bc, &keys).await?;
    let storage = Storage::open(&data)?;
    let plan = plan(&root, &cdn, (&bc, &cc, &keys), &row, &storage, opts, rep).await?;
    let bytes: u64 = plan.missing.values().sum();
    let in_archives = plan.locs.values().filter(|l| matches!(l, Loc::Archive { .. })).count();
    rep(Event::Log(format!(
        "{} of {} blobs to fetch (~{:.1} MiB), {} in archives, {} loose",
        plan.missing.len(),
        plan.selected,
        bytes as f64 / 1048576.0,
        in_archives,
        plan.missing.len() - in_archives
    )));
    if opts.dry_run {
        return Ok(());
    }

    // Known before the download, so that the time left has the files written after it.
    let todo = stale_files(inst, game, &files, &row);
    let mut prog = Prog::new(&plan);
    prog.flow.files_left = todo.iter().map(|(_, e)| e.size).sum();
    if !plan.missing.is_empty() {
        let mut upd = Some(Storage::open(&data)?.begin_update()?);
        let mut uncommitted = 0;
        let fetched = fetch_all(&cdn, &plan, opts, &mut prog, rep, |ekey, blob| {
            // Commit as we go: a large install that is interrupted keeps what it already downloaded.
            if uncommitted >= BATCH_BYTES {
                if let Some(full) = upd.take() {
                    full.commit()?;
                }
                uncommitted = 0;
            }
            if upd.is_none() {
                upd = Some(Storage::open(&data)?.begin_update()?);
            }
            upd.as_mut().context("the storage is not open")?.append(ekey, blob)?;
            uncommitted += blob.len() as u64;
            Ok(blob.len() as u64)
        })
        .await;
        // What was stored before a cancel or an error is whole, so it is kept too.
        let committed = upd.map_or(Ok(()), |u| u.commit());
        fetched?;
        committed?;
    }

    save_configs(&root, &remote, &bc_text, &cc_text)?;
    report_new(&inst.root, todo.iter().map(|(p, _)| p), rep);
    write_files(&Storage::open(&data)?, &cdn, (&bc, &keys), todo, opts, &mut prog, rep).await?;
    // A fresh install has no build yet.
    if let Ok(old) = cleanup::installed_files(&root, &row.build_key, &Storage::open(&data)?, &keys) {
        cleanup::remove_files(inst, &game.product, &old, &files, &row.tags)?;
    }
    // Once listed as installed, one whose files are about to be deleted could not be installed again.
    check_cancel(opts)?;
    rewrite_build_info(inst, game, &root, &remote, entry)?;
    rep(Event::Log(format!("updated to {}", remote.versions_name)));
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Relist {
    Listed,
    /// Something is missing, getting that is an update.
    Incomplete,
    /// All of it is there, but the official client or a game may use the folder: neither cares about the lock.
    InUse,
}

/// Lists `game` in `.build.info` again when all of its newest build is there: the official client leaves out finished
/// versions too.
pub async fn relist(game: &Game) -> Result<Relist> {
    // Each reads all the program files of its version, and they share one `.build.info`.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    relist_build(game, &crate::fresh::fetch_remote(&game.region, &game.product).await?).await
}

async fn relist_build(game: &Game, remote: &crate::fresh::Remote) -> Result<Relist> {
    let root = game.root.join(installed_info(&remote.cdn, &remote.cdn_entry, &remote.version).await?.storage);
    if whole(game, remote, &root).await?.is_none() {
        return Ok(Relist::Incomplete);
    }
    // While a game starts, only Proton is there.
    let in_use = || agent_running() || game_running(&game.root) || !game_pids(&game.root, &game.root).is_empty();
    if in_use() {
        return Ok(Relist::InUse);
    }
    let _lock = lock_folder(&game.root)?;
    // Again, now that nothing else works in the folder: the first look may have taken a while.
    let Some((inst, tags)) = whole(game, remote, &root).await? else { return Ok(Relist::Incomplete) };
    if in_use() {
        return Ok(Relist::InUse);
    }
    save_configs(&root, &remote.version, &remote.bc_text, &remote.cc_text)?;
    // An unfinished row that is still there may name other tags than the ones looked for.
    let game = Game { modify: Some(tags), ..game.clone() };
    rewrite_build_info(&inst, &game, &root, &remote.version, &remote.cdn_entry)?;
    Ok(Relist::Listed)
}

/// The install with a row for `game`, and its tags, if `.build.info` leaves it out although all of `remote` is there. Only
/// looks at what is on the disk.
async fn whole(game: &Game, remote: &crate::fresh::Remote, root: &Path) -> Result<Option<(Install, String)>> {
    let mut inst = Install::open(&game.root)?;
    let Some(tags) = inst.tags_of(game).filter(|_| game.modify.is_none() && inst.unlisted().contains(&game.product)) else { return Ok(None) };
    let (cdn, bc, keys) = (&remote.cdn, &remote.bc, &remote.keys);
    let storage = Storage::open(&root.join("data"))?;
    // An older or damaged build lacks these, and they would be downloaded.
    let stored = |key: Option<Key>| stored_manifest(&storage, &key?, keys);
    let (Some(files), Some(_)) = (stored(bc.install.1), stored(bc.download.1)) else { return Ok(None) };
    let files = InstallManifest::parse(&files)?;
    let tags = crate::fresh::in_region(&tags, &files.tags.iter().map(|t| (t.name.clone(), t.kind)).collect::<Vec<_>>(), &game.region);
    // The official client leaves that column empty for World of Warcraft.
    let row = BuildInfoRow { install_key: None, ..crate::fresh::render_row(game, remote, &tags, false) };
    let (missing, _) = missing(cdn, (bc, keys), &row, &storage).await?;
    // The patch manifest is not needed to run, and some builds do not have it here.
    if missing.keys().any(|k| Some(*k) != bc.patch) || !stale_files(&inst, game, &files, &row).is_empty() {
        return Ok(None);
    }
    // One left of an install that broke off can be of another region.
    inst.info.rows.retain(|r| r.product != game.product);
    inst.info.rows.push(row);
    Ok(Some((inst, tags)))
}

/// What the game's own configuration says. Only that knows where its storage is: a folder that looks like one can be a copy.
pub(crate) async fn installed_info(cdn: &CdnClient, entry: &CdnEntry, v: &VersionEntry) -> Result<crate::fresh::ProductInfo> {
    match v.product_config {
        Some(_) => crate::fresh::fetch_info(cdn, entry, v).await,
        None => crate::fresh::ProductInfo::parse(b"{}"),
    }
}

fn save_configs(root: &Path, v: &VersionEntry, bc: &str, cc: &str) -> Result<()> {
    for (hash, text) in [(&v.build_config, bc), (&v.cdn_config, cc)] {
        let p = root.join("config").join(&hash[0..2]).join(&hash[2..4]).join(hash);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, text)?;
    }
    Ok(())
}

fn rewrite_build_info(inst: &Install, game: &Game, root: &Path, v: &VersionEntry, cdn: &CdnEntry) -> Result<()> {
    let mut info = crate::install::read_build_info(&inst.root)?;
    // Another version's unfinished install would keep this one from starting; that comes back when it is done.
    info.rows.retain(|r| !r.build_key.is_empty());
    // An install beside other versions is not listed before it is done.
    if info.product(&game.product).is_none() {
        info.rows.push(inst.row(&game.product)?.clone());
    }
    let row = info.rows.iter_mut().find(|r| r.product == game.product).context("product row vanished")?;
    row.build_key = v.build_config.clone();
    row.cdn_key = v.cdn_config.clone();
    row.version = v.versions_name.clone();
    if let Some(tags) = &game.modify {
        row.tags = tags.clone();
    }
    row.key_ring = v.key_ring.clone();
    row.cdn_path = cdn.path.clone();
    row.cdn_hosts = cdn.hosts.clone();
    row.cdn_servers = cdn.servers.clone();
    let path = inst.root.join(".build.info");
    // The install folder itself may be read-only (Battle.net installs on NTFS often are), so the backup goes to the storage.
    let _ = std::fs::copy(&path, root.join(".build.info.bnr-bak"));
    write_replace(&path, info.render().as_bytes())?;
    Ok(())
}

/// Replaces a file by writing a temporary one next to it and renaming; when the folder does not allow new files or
/// the file is a mount of its own, the existing file is rewritten in place instead.
pub(crate) fn write_replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("bnr-tmp");
    let replaced = std::fs::write(&tmp, bytes).and_then(|()| {
        // Who may read it stays as it was; not every drive knows permissions.
        let _ = path.metadata().and_then(|m| std::fs::set_permissions(&tmp, m.permissions()));
        std::fs::rename(&tmp, path)
    });
    let Err(e) = replaced else { return Ok(()) };
    let _ = std::fs::remove_file(&tmp);
    // A file mounted on its own can sit in a read-only folder.
    let in_place = matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ResourceBusy | std::io::ErrorKind::ReadOnlyFilesystem);
    if in_place && path.is_file() { std::fs::write(path, bytes) } else { Err(e) }
}

fn md5_file(p: &Path) -> std::io::Result<Key> {
    let mut h = Md5::new();
    let mut f = std::fs::File::open(p)?;
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize().into())
}

/// Whether the file at `path` has this content already.
pub(crate) fn holds(path: &Path, ckey: &Key) -> bool {
    path.is_file() && md5_file(path).is_ok_and(|h| h == *ckey)
}

/// Finds `rel` under `base` ignoring case in each component, so Windows-style duplicates map to one file.
pub(crate) fn resolve_case(base: &Path, rel: &str) -> PathBuf {
    resolve_known(&mut HashMap::new(), base, rel)
}

/// `resolve_case` for the files of one list, which `known` is kept for: Blizzard's lists can spell a folder in two ways, and
/// before anything is written nothing on the disk tells that it is the same.
fn resolve_known(known: &mut HashMap<String, PathBuf>, base: &Path, rel: &str) -> PathBuf {
    let (mut cur, mut key) = (base.to_path_buf(), String::new());
    for comp in rel.split('\\').filter(|c| !c.is_empty()) {
        key = format!("{key}/{}", comp.to_ascii_lowercase());
        cur = known.entry(key.clone()).or_insert_with(|| {
            let found = std::fs::read_dir(&cur).ok().and_then(|rd| {
                rd.flatten().map(|e| e.file_name()).find(|n| n.to_string_lossy().eq_ignore_ascii_case(comp))
            });
            cur.join(found.unwrap_or_else(|| comp.into()))
        }).clone();
    }
    cur
}

/// The loose files of the install manifest (Wow.exe, DLLs, ...) that are missing or differ, and where they go.
fn stale_files<'a>(inst: &Install, game: &Game, man: &'a InstallManifest, row: &BuildInfoRow) -> Vec<(PathBuf, &'a InstallEntry)> {
    let game_dir = inst.play_dir(&game.product);
    let tags = manifest_tag_list(&man.tags);
    let wanted = Wanted::new(&tags, &tag_groups(&row.tags));
    let entries = man.entries.iter().filter(|e| wanted.accepts(|t| man.entry_has_tag(e, t)));
    let mut known = HashMap::new();
    entries.map(|e| (resolve_known(&mut known, &game_dir, &e.name), e)).filter(|(path, e)| !holds(path, &e.ckey)).collect()
}

/// Writes the loose files next to the CASC data.
async fn write_files(storage: &Storage, cdn: &CdnClient, (bc, keys): (&BuildConfig, &KeyRing), todo: Vec<(PathBuf, &InstallEntry)>, opts: &Options, prog: &mut Prog, rep: Reporter<'_>) -> Result<()> {
    if todo.is_empty() {
        return Ok(());
    }
    rep(Event::Log(format!("{} loose files to write, fetching encoding table", todo.len())));
    prog.report(cdn, rep);
    let enc = EncodingFile::parse(&fetch_manifest(cdn, &bc.encoding.1, keys, Some(storage)).await?)?;
    for (path, e) in todo {
        check_cancel(opts)?;
        let started = Instant::now();
        let (_, ekeys) = enc.ekeys_for_ckey(&e.ckey).with_context(|| format!("{} not in encoding", e.name))?;
        let ekey = ekeys.first().context("empty ekey list")?;
        let raw = if storage.contains(ekey) {
            storage.read_blob(ekey)?
        } else {
            cdn.fetch(Kind::Data, &hex_key(ekey), false).await?.to_vec()
        };
        let data = blte::decode_with(&raw, keys)?;
        if <[u8; 16]>::from(Md5::digest(&data)) != e.ckey {
            bail!("{}: decoded content does not match its content key", e.name);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_replace(&path, &data)?;
        rep(Event::Log(format!("wrote {}", path.display())));
        prog.flow.written += data.len() as u64;
        prog.flow.writing += started.elapsed();
        prog.flow.files_left = prog.flow.files_left.saturating_sub(e.size);
        prog.report(cdn, rep);
    }
    Ok(())
}

/// Installs or updates a containerless product: the install manifest's files are plain files under `root`. Those already
/// there are kept, so an interrupted install goes on where it stopped.
pub(crate) async fn install_files(root: &Path, remote: &crate::fresh::Remote, tags: &[Vec<String>], opts: &Options, rep: Reporter<'_>) -> Result<InstallManifest> {
    let cdn = &remote.cdn;
    let man = install_manifest(cdn, &remote.bc, &remote.keys).await?;
    let mtags = manifest_tag_list(&man.tags);
    let wanted = Wanted::new(&mtags, tags);
    let enc = EncodingFile::parse(&fetch_manifest(cdn, &remote.bc.encoding.1, &remote.keys, None).await?)?;
    // One blob per file.
    let mut files: HashMap<Key, Vec<(PathBuf, Key)>> = HashMap::new();
    let mut missing: HashMap<Key, u64> = HashMap::new();
    let mut known = HashMap::new();
    for e in man.entries.iter().filter(|e| wanted.accepts(|t| man.entry_has_tag(e, t))) {
        let (_, ekeys) = enc.ekeys_for_ckey(&e.ckey).with_context(|| format!("{} not in encoding", e.name))?;
        let ekey = *ekeys.first().context("empty ekey list")?;
        check_cancel(opts)?;
        let path = resolve_known(&mut known, root, &e.name);
        if holds(&path, &e.ckey) {
            continue;
        }
        files.entry(ekey).or_default().push((path, e.ckey));
        missing.insert(ekey, e.size);
    }
    rep(Event::Log(format!("{} files, {:.1} MiB", missing.len(), missing.values().sum::<u64>() as f64 / 1048576.0)));
    if missing.is_empty() || opts.dry_run {
        return Ok(man);
    }
    let cache = root.join(".bnr-cache");
    report_new(root, files.values().flatten().map(|(p, _)| p).chain([&cache]), rep);
    let locs = locate(&cache, cdn, &remote.cc, &missing, opts, rep).await?;
    let plan = Plan { missing, locs, selected: 0 };
    let mut prog = Prog::new(&plan);
    fetch_all(cdn, &plan, opts, &mut prog, rep, |ekey, blob| {
        let data = blte::decode_with(blob, &remote.keys)?;
        let sum = <[u8; 16]>::from(Md5::digest(&data));
        let targets = files.get(ekey).map(Vec::as_slice).unwrap_or(&[]);
        for (path, ckey) in targets {
            if &sum != ckey {
                bail!("{}: decoded content does not match its content key", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            write_replace(path, &data)?;
        }
        Ok((data.len() * targets.len()) as u64)
    })
    .await?;
    let _ = std::fs::remove_dir_all(&cache);
    Ok(man)
}

/// An argument as a lower case path with `/`, and whether it is a full one.
fn as_path(arg: &str) -> (String, bool) {
    let arg = arg.trim_start_matches('"').to_lowercase().replace('\\', "/");
    let full = arg.starts_with('/') || arg.as_bytes().get(1) == Some(&b':');
    (arg, full)
}

/// An argument that is a path to an `.exe` below a folder called `folder` (lower case).
fn is_exe_in(arg: &str, folder: &str) -> bool {
    let (arg, full) = as_path(arg);
    full && arg.split_once(&format!("/{folder}/")).is_some_and(|(_, rest)| rest.contains(".exe"))
}

/// The arguments of a command line that name an `.exe` below a folder called `folder` (lower case). Only one that is a
/// path counts: a script or an editor that merely mentions both is no game.
fn args_in<'a>(cmdline: &'a str, folder: &'a str) -> impl Iterator<Item = &'a str> {
    cmdline.split('\0').filter(move |arg| is_exe_in(arg, folder))
}

/// The same for a program of the game itself, not Proton starting one.
fn is_program_of(cmdline: &str, folder: &str) -> bool {
    cmdline.split('\0').next().is_some_and(|arg| is_exe_in(arg, folder))
}

/// The name of an install root, as `is_exe_in` wants it.
fn folder_name(root: &Path) -> Option<String> {
    root.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

/// The file of the program called `name`, out of its `/proc/<pid>/maps`.
fn mapped_exe<'a>(name: &str, maps: &'a str) -> Option<&'a str> {
    let mut paths = maps.lines().filter_map(|l| l.find('/').map(|i| &l[i..]));
    // The `.exe` may be left out of the name.
    let short = name.rsplit('/').next();
    paths.find(|p| p.rsplit('/').next().map(str::to_lowercase).is_some_and(|file| file.strip_suffix(".exe").is_some_and(|f| short == Some(f) || name.contains(&file))))
}

/// Every process with its command line. Wine shows a program the way its parent called it: one called by its bare name
/// gets the file it runs from put first.
fn processes() -> impl Iterator<Item = (u32, String)> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid: u32 = e.file_name().to_string_lossy().parse().ok()?;
        let cmd = std::fs::read(e.path().join("cmdline")).ok()?;
        let mut cmd = String::from_utf8_lossy(&cmd).into_owned();
        let (name, full) = as_path(cmd.split('\0').next().unwrap_or_default());
        let in_wine = || std::fs::read_link(e.path().join("exe")).is_ok_and(|p| p.file_name().is_some_and(|f| f.to_string_lossy().contains("wine")));
        if !full && (name.contains(".exe") || in_wine()) {
            let maps = std::fs::read(e.path().join("maps")).unwrap_or_default();
            if let Some(exe) = mapped_exe(&name, &String::from_utf8_lossy(&maps)) {
                cmd.insert_str(0, &format!("{exe}\0"));
            }
        }
        Some((pid, cmd))
    })
}

/// `dir`, which is `root` or a folder in it, as `is_exe_in` wants it.
fn folder_in(root: &Path, dir: &Path) -> Option<String> {
    root.parent().and_then(|p| dir.strip_prefix(p).ok()).map(|f| f.to_string_lossy().to_lowercase())
}

/// Pids of everything that runs a program from `dir`, which is `root` or a folder in it, Proton included. Not those of
/// another install in a folder of the same name.
pub(crate) fn game_pids(root: &Path, dir: &Path) -> Vec<u32> {
    let Some(folder) = folder_in(root, dir) else { return vec![] };
    processes().filter(|(pid, cmd)| args_in(cmd, &folder).any(|arg| is_here(*pid, arg, dir) != Some(false))).map(|(pid, _)| pid).collect()
}

/// Those of `roots` a game runs in, with one look at the processes.
pub fn running_in<'a>(roots: impl Iterator<Item = &'a Path>) -> Vec<&'a Path> {
    let running: Vec<String> = processes().map(|(_, cmd)| cmd).collect();
    roots.filter(|r| folder_name(r).is_some_and(|name| running.iter().any(|cmd| is_program_of(cmd, &name)))).collect()
}

/// Whether `arg` of the process `pid`, a path to an `.exe`, is a file in `dir`, or one in another folder of that name.
/// None when nothing tells.
fn is_here(pid: u32, arg: &str, dir: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    // Not the text of the path: links and mounts give one folder many.
    let id = |p: &Path| p.metadata().ok().map(|m| (m.dev(), m.ino()));
    let dir = id(dir)?;
    let place = |file: &Path| {
        let within = file.ancestors().any(|a| id(a) == Some(dir));
        (within || file.exists()).then_some(within)
    };
    let read = |what: &str| String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/{what}")).unwrap_or_default()).into_owned();
    let arg = arg.trim_start_matches('"').replace('\\', "/");
    let path = arg.to_ascii_lowercase().find(".exe").map_or(&arg[..], |i| &arg[..i + 4]);
    let path = path.strip_prefix("Z:").or_else(|| path.strip_prefix("z:")).unwrap_or(path);
    let named = if path.starts_with('/') {
        place(Path::new(path))
    } else {
        // Two prefixes can both have the game as `C:\...`.
        let env = read("environ");
        let var = |name: &str| env.split('\0').find_map(|v| v.strip_prefix(name)).map(PathBuf::from);
        let prefixes = [var("STEAM_COMPAT_DATA_PATH="), var("WINEPREFIX=")].into_iter().flatten().flat_map(|p| [p.join("pfx"), p]);
        prefixes.filter_map(|p| crate::import::drive_path(&p, path)).find_map(|file| place(&file))
    };
    named.or_else(|| place(Path::new(mapped_exe(&path.to_lowercase(), &read("maps"))?)))
}

/// The programs from `dir`, which is `root` or a folder in it, that run. Proton alone does not count: it stays until
/// everything in the Wine prefix has ended. `unsure`: whether one counts that may be of another install in a folder of
/// the same name.
pub(crate) fn programs_here(root: &Path, dir: &Path, unsure: bool) -> Vec<u32> {
    let Some(folder) = folder_in(root, dir) else { return vec![] };
    let here = |(pid, cmd): &(u32, String)| is_here(*pid, cmd.split('\0').next().unwrap_or_default(), dir).unwrap_or(unsure);
    processes().filter(|(_, cmd)| is_program_of(cmd, &folder)).filter(here).map(|(pid, _)| pid).collect()
}

/// Whether the process has a connection to `port` of another machine.
pub(crate) fn connected_to(pid: u32, port: u16) -> bool {
    let port = format!(":{port:04X}");
    let tables = ["tcp", "tcp6"].map(|t| std::fs::read_to_string(format!("/proc/{pid}/net/{t}")).unwrap_or_default());
    // Local address, remote address, state (01: connected), ..., inode.
    let open = tables.iter().flat_map(|t| t.lines().map(|l| l.split_whitespace().collect::<Vec<_>>())).filter(|f| f.len() > 9 && f[2].ends_with(&port) && f[3] == "01");
    let sockets: Vec<PathBuf> = open.map(|f| format!("socket:[{}]", f[9]).into()).collect();
    !sockets.is_empty() && std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten().any(|f| std::fs::read_link(f.path()).is_ok_and(|l| sockets.contains(&l)))
}

pub fn game_running(root: &Path) -> bool {
    // A game started elsewhere may name the folder a link leads to.
    let real = root.canonicalize().ok();
    !running_in([Some(root), real.as_deref()].into_iter().flatten()).is_empty()
}

/// Whether `cmdline` is the program the official client updates games with. One without its folder may be it.
fn is_agent(cmdline: &str) -> bool {
    let (arg, full) = as_path(cmdline.split('\0').next().unwrap_or_default());
    arg.trim_end_matches('"').rsplit('/').next() == Some("agent.exe") && (!full || arg.contains("/battle.net/"))
}

pub(crate) fn agent_running() -> bool {
    processes().any(|(_, cmd)| is_agent(&cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_download_counts_what_it_receives_and_stores() {
        use std::io::{Read, Write};
        let blob = |text: &[u8]| [b"BLTE\0\0\0\0N", text].concat();
        let (one, two) = (blob(b"first"), blob(b"the second"));
        let body = [&one[..], &two].concat();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = server.local_addr().unwrap().to_string();
        let sent = body.clone();
        std::thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let _ = c.read(&mut [0; 4096]).unwrap();
            write!(c, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sent.len()).unwrap();
            c.write_all(&sent).unwrap();
        });
        let key = |b: &[u8]| -> Key { Md5::digest(b).into() };
        let at = |offset: usize, b: &[u8]| Loc::Archive { archive: [7; 16], offset: offset as u32, size: b.len() as u32 };
        // The list names no size for the second one, as for the manifests; the archive does.
        let plan = Plan { missing: [(key(&one), one.len() as u64), (key(&two), 0)].into(), locs: [(key(&one), at(0, &one)), (key(&two), at(one.len(), &two))].into(), selected: 2 };
        let opts = Options { dry_run: false, force: false, concurrency: 2, cancel: Arc::default(), limiter: RateLimiter::new(0) };
        let last = std::sync::Mutex::new(None);
        let rep = |e: Event| {
            if let Event::Progress { bytes_done, bytes_total, flow, .. } = e {
                *last.lock().unwrap() = Some((bytes_done, bytes_total, flow.received, flow.written));
            }
        };
        let mut stored = vec![];
        let cdn = CdnClient::new(vec![host], "tpr/x".into());
        fetch_all(&cdn, &plan, &opts, &mut Prog::new(&plan), &rep, |k, b| {
            stored.push(*k);
            Ok(b.len() as u64)
        })
        .await
        .unwrap();
        assert_eq!(stored, [key(&one), key(&two)]);
        let all = body.len() as u64;
        assert_eq!(*last.lock().unwrap(), Some((all, all, all, all)));
    }

    #[tokio::test]
    async fn a_version_the_official_client_left_out_is_listed_again_when_it_is_complete() {
        let d = tempfile::tempdir().unwrap();
        let (data, dir) = (d.path().join("Data/data"), d.path().join("_classic_"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".flavor.info"), "Product Flavor!STRING:0\nwow_classic\n").unwrap();
        std::fs::write(dir.join("WowClassic.exe"), "new").unwrap();
        let blob = |content: &[u8]| -> (Key, Vec<u8>) {
            let b = [b"BLTE\0\0\0\0N", content].concat();
            (Md5::digest(&b).into(), b)
        };
        let tag = b"Windows\0\0\x01\x80EU\0\0\x02\x80US\0\0\x02\x80";
        let install = blob(&[&b"IN\x01\x10\0\x03\0\0\0\x01"[..], tag, b"WowClassic.exe\0", &Md5::digest("new"), &3u32.to_be_bytes()].concat());
        let (piece, encoding) = (blob(b"piece"), blob(b"encoding"));
        let download = blob(&[&b"DL\x01\x10\0\0\0\0\x01\0\x03"[..], &piece.0, &[0, 0, 0, 0, 5, 0], tag].concat());
        let pair = |(key, _): &(Key, Vec<u8>)| format!("{} {}", "0".repeat(32), hex_key(key));
        let bc_text = format!("root = {0}\ninstall = {1}\ndownload = {2}\nencoding = {3}\npatch = {0}\n", "0".repeat(32), pair(&install), pair(&download), pair(&encoding));
        let cc_text = format!("archives = {}\n", "0".repeat(32));
        let remote = crate::fresh::Remote {
            version: VersionEntry { region: "eu".into(), build_config: "ab".repeat(16), cdn_config: "cd".repeat(16), key_ring: None, build_id: 2, versions_name: "5.5.4.2".into(), product_config: None },
            cdn_entry: CdnEntry { name: "eu".into(), path: "tpr/wow".into(), hosts: vec![], servers: vec![], config_path: String::new() },
            cdn: CdnClient::new(vec!["127.0.0.1:1".into()], "tpr/x".into()),
            bc: BuildConfig::parse(&bc_text).unwrap(),
            cc: CdnConfig::parse(&cc_text).unwrap(),
            bc_text,
            cc_text,
            keys: KeyRing::new(),
        };
        let choice = crate::config::InstallChoice { locale: "enUS".into(), speech: None, skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled: false };
        let mut game = crate::fresh::new_game("wow_classic", d.path(), "eu", None, &Default::default(), choice);
        let other = BuildInfoRow { product: "wow".into(), build_key: "ef".repeat(16), ..crate::fresh::render_row(&game, &remote, "Windows", true) };
        let listed = |game: &Game, tags| BuildInfoRow { install_key: None, ..crate::fresh::render_row(game, &remote, tags, true) };
        let rows = || crate::install::read_build_info(d.path()).unwrap().rows;
        let write = |rows| std::fs::write(d.path().join(".build.info"), bnet_ngdp::buildinfo::BuildInfo { rows }.render()).unwrap();
        write(vec![other.clone()]);
        Storage::create(&data, "z:/x/Data/data").unwrap();
        let add = |blobs: &[&(Key, Vec<u8>)]| {
            let mut u = Storage::open(&data).unwrap().begin_update().unwrap();
            blobs.iter().for_each(|(k, b)| u.append(k, b).unwrap());
            u.commit().unwrap();
        };
        // It stays out as long as anything is missing: its languages, the new build, a piece of that, or a program file.
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        game.installed_tags = Some("Windows".into());
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        let damaged = (install.0, [&install.1[..install.1.len() - 1], b"?"].concat());
        add(&[&damaged, &download, &encoding, &piece]);
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        for lacks in [&download, &encoding, &piece] {
            std::fs::remove_dir_all(&data).unwrap();
            Storage::create(&data, "z:/x/Data/data").unwrap();
            add(&[&install, &download, &encoding, &piece].into_iter().filter(|b| b.0 != lacks.0).collect::<Vec<_>>());
            assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        }
        add(&[&piece]);
        std::fs::write(dir.join("WowClassic.exe"), "old").unwrap();
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        assert_eq!(rows(), std::slice::from_ref(&other));
        std::fs::write(dir.join("WowClassic.exe"), "new").unwrap();
        let picked = Game { modify: Some("Windows HighRes".into()), ..game.clone() };
        assert_eq!(relist_build(&picked, &remote).await.unwrap(), Relist::Incomplete);
        // Of a game that starts, only Proton is there at first. It is told apart from one that lacks something.
        let exe = dir.join("WowClassic.exe");
        let mut proton = std::process::Command::new("bash").args(["-c", "read _", "proton", exe.to_str().unwrap()]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::InUse);
        assert!(!game_running(d.path()));
        std::fs::write(&exe, "old").unwrap();
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        std::fs::write(&exe, "new").unwrap();
        proton.kill().unwrap();
        proton.wait().unwrap();
        assert_eq!(rows(), std::slice::from_ref(&other));
        // It waits for who else works in the folder, and looks again after that.
        let (lock, exe) = (lock_folder(d.path()).unwrap(), dir.join("WowClassic.exe"));
        let other_launcher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(exe, "old").unwrap();
            drop(lock);
        });
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete);
        other_launcher.join().unwrap();
        assert_eq!(rows(), std::slice::from_ref(&other));
        std::fs::write(dir.join("WowClassic.exe"), "new").unwrap();
        // A row left of an install that broke off names more than what was looked for.
        for left in [None, Some(crate::fresh::render_row(&game, &remote, "Windows HighRes", false))] {
            write(std::iter::once(other.clone()).chain(left).collect());
            assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Listed);
            assert_eq!(rows(), [other.clone(), listed(&game, "Windows")]);
        }
        assert!(d.path().join("Data/config/ab/ab").join("ab".repeat(16)).is_file());
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Incomplete, "it is listed now");
        // Another region was set since.
        write(vec![other.clone(), crate::fresh::render_row(&game, &remote, "Windows EU", false)]);
        (game.installed_tags, game.region) = (Some("Windows EU".into()), "us".into());
        assert_eq!(relist_build(&game, &remote).await.unwrap(), Relist::Listed);
        assert_eq!(rows()[1], listed(&game, "Windows US"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_next_piece_downloads_while_one_is_stored() {
        use std::io::{Read, Write};
        let blob: &[u8] = b"BLTE\0\0\0\0Nsame";
        let key: Key = Md5::digest(blob).into();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = server.local_addr().unwrap().to_string();
        let (asked, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in server.incoming() {
                let mut c = c.unwrap();
                let _ = c.read(&mut [0; 4096]).unwrap();
                let _ = asked.send(());
                write!(c, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", blob.len()).unwrap();
                c.write_all(blob).unwrap();
            }
        });
        // One download at a time, of two pieces too far apart to be fetched as one.
        let other: Key = [9; 16];
        let at = |offset| Loc::Archive { archive: [7; 16], offset, size: blob.len() as u32 };
        let plan = Plan { missing: [(key, 1), (other, 1)].into(), locs: [(key, at(0)), (other, at(1 << 20))].into(), selected: 2 };
        let opts = Options { dry_run: false, force: false, concurrency: 1, cancel: Arc::default(), limiter: RateLimiter::new(0) };
        let cdn = CdnClient::new(vec![host], "tpr/x".into());
        let r = fetch_all(&cdn, &plan, &opts, &mut Prog::new(&plan), &|_| {}, move |_, _| {
            for _ in 0..2 {
                requests.recv_timeout(Duration::from_secs(10)).context("the download waits for the disk")?;
            }
            bail!("disk full")
        })
        .await;
        assert_eq!(r.unwrap_err().to_string(), "disk full");
    }

    #[test]
    fn an_update_records_its_build_in_a_row_without_a_product_name() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let header = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
        std::fs::write(root.join(".build.info"), format!("{header}\nus|1|aa|bb||0|tpr/fenris|h|s|tags||t|1.0||\n")).unwrap();
        let mut db = crate::wire::Writer::default();
        db.string(2, "fenris");
        std::fs::write(root.join(".product.db"), &db.0).unwrap();
        std::fs::create_dir_all(root.join("Data")).unwrap();
        let inst = Install::open(root).unwrap();
        let game = Game { product: "fenris".into(), root: root.into(), region: "us".into(), prefix: None, runtime: None, launcher: crate::config::Launcher::Proton, launcher_login: false, launch_key: None, exe: None, args: vec![], env: Default::default(), install: None, update_mode: None, locale: None, speech: None, modify: None, installed_tags: None };
        let v = VersionEntry { region: "us".into(), build_config: "cc".into(), cdn_config: "dd".into(), key_ring: None, build_id: 2, versions_name: "2.0".into(), product_config: None };
        let cdn = CdnEntry { name: "us".into(), path: "tpr/fenris".into(), hosts: vec!["h".into()], servers: vec![], config_path: String::new() };
        rewrite_build_info(&inst, &game, &root.join("Data"), &v, &cdn).unwrap();
        let row = Install::open(root).unwrap().row("fenris").unwrap().clone();
        assert_eq!((row.build_key.as_str(), row.cdn_key.as_str(), row.version.as_str()), ("cc", "dd", "2.0"));

        // Picking other languages is an update of its own, done once they are recorded.
        assert!(is_current(&row, &v, &game));
        let game = Game { modify: Some("Windows frFR".into()), ..game };
        assert!(!is_current(&row, &v, &game));
        rewrite_build_info(&inst, &game, &root.join("Data"), &v, &cdn).unwrap();
        assert!(is_current(Install::open(root).unwrap().row("fenris").unwrap(), &v, &game));

        // One that was not listed while it was installed is added, and another's unfinished install goes.
        let mut inst = Install::open(root).unwrap();
        for p in ["fenrisb", "fenrisc"] {
            inst.info.rows.push(bnet_ngdp::buildinfo::BuildInfoRow { product: p.into(), build_key: String::new(), ..inst.info.rows[0].clone() });
        }
        let game = Game { product: "fenrisb".into(), modify: None, ..game };
        rewrite_build_info(&inst, &game, &root.join("Data"), &v, &cdn).unwrap();
        let rows = Install::open(root).unwrap().info.rows;
        assert_eq!(rows.iter().map(|r| (r.product.as_str(), r.build_key.as_str())).collect::<Vec<_>>(), [("fenris", "cc"), ("fenrisb", "cc")]);
    }

    #[test]
    fn a_program_called_by_name_is_found_by_its_file() {
        // As Wine maps them: other files come before the program's own.
        let maps = "140000000-140001000 r--p 00000000 00:22 1 /proton/ntoskrnl.exe\n150000000-150001000 r--p 00000000 00:22 2 /Games/My Game/_retail_/Game.exe\n";
        let file = Some("/Games/My Game/_retail_/Game.exe");
        assert_eq!(mapped_exe("game.exe", maps), file);
        assert_eq!(mapped_exe("game", maps), file, "without its ending");
        assert_eq!(mapped_exe("other", maps), None);
    }

    #[test]
    fn the_official_clients_update_program_is_recognized() {
        assert!(is_agent("C:\\ProgramData\\Battle.net\\Agent\\Agent.8999\\Agent.exe\0--locale=enUS"));
        assert!(is_agent("/p/drive_c/ProgramData/Battle.net/Agent/Agent.exe\0Agent.exe"));
        assert!(is_agent("Agent.exe\0--session=1"));
        assert!(!is_agent("C:\\Program Files\\Other\\Agent.exe") && !is_agent("agent\0Agent.exe") && !is_agent("/usr/bin/ssh-agent"));
    }

    #[test]
    fn only_a_program_in_the_folder_counts_as_the_game() {
        for game in [
            "W:\\Games\\Overwatch\\_retail_\\Overwatch.exe\0-uid\0pro",
            "\"W:\\Games\\Overwatch\\_retail_\\Overwatch.exe\" -uid pro",
            "python3\0/opt/proton\0waitforexitandrun\0/mnt/Games/Overwatch/_retail_/Overwatch.exe",
            "c:\\windows\\system32\\steam.exe\0Z:\\mnt\\Games\\Overwatch\\Overwatch Launcher.exe",
        ] {
            assert!(args_in(game, "overwatch").next().is_some(), "{game}");
        }
        assert!(is_program_of("W:\\Games\\Overwatch\\_retail_\\Overwatch.exe\0-uid\0pro", "overwatch"));
        assert!(!is_program_of("c:\\windows\\system32\\steam.exe\0Z:\\mnt\\Games\\Overwatch\\Overwatch.exe", "overwatch"), "Proton");
        for other in [
            "zsh\0-c\0ls /mnt/Games/Overwatch/_retail_/Overwatch.exe",
            "agent\0--prompt\0overwatch is queued\0tool.exe",
            "C:\\Battle.net\\Battle.net.exe\0--game=overwatch",
            "/mnt/Games/Overwatch Dev/tool.exe",
            "/usr/bin/edit\0/mnt/Games/Overwatch/notes.txt",
        ] {
            assert!(args_in(other, "overwatch").next().is_none(), "{other}");
        }
    }

    #[test]
    fn replacing_a_file_works_in_a_folder_that_takes_no_new_files() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(".build.info");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = write_replace(&f, b"new contents");
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        r.unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new contents");
        assert!(!d.path().join(".build.bnr-tmp").exists());
    }

    #[test]
    fn jobs_coalesce_near_ranges_and_split_far_ones() {
        let a: Key = [1; 16];
        let mut locs = HashMap::new();
        for (i, (off, size)) in [(0u32, 100u32), (150, 100), (10_000_000, 50)].into_iter().enumerate() {
            locs.insert([i as u8 + 10; 16], Loc::Archive { archive: a, offset: off, size });
        }
        locs.insert([99; 16], Loc::Loose);
        let (mut jobs, loose) = build_jobs(&locs);
        jobs.sort_by_key(|j| j.start);
        assert_eq!(loose, vec![[99u8; 16]]);
        assert_eq!(jobs.len(), 2);
        assert_eq!((jobs[0].start, jobs[0].len, jobs[0].parts.len()), (0, 250, 2));
        assert_eq!(jobs[0].parts[1].rel, 150);
        assert_eq!((jobs[1].start, jobs[1].len), (10_000_000, 50));
    }

    #[test]
    fn only_what_an_install_makes_is_reported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("Data")).unwrap();
        let seen = std::sync::Mutex::new(vec![]);
        let rep = |e: Event| if let Event::New(n) = e { seen.lock().unwrap().extend(n) };
        let paths = ["Data/data/x", "Game.exe", "locales/a.pak", "locales/b.pak"].map(|p| d.path().join(p));
        report_new(d.path(), paths.iter(), &rep);
        report_new(d.path(), paths[..1].iter(), &rep);
        assert_eq!(*seen.lock().unwrap(), ["Game.exe", "locales"]);
    }

    #[test]
    fn a_program_is_told_from_one_in_another_folder_of_that_name() {
        let d = tempfile::tempdir().unwrap();
        let (game, other) = (d.path().join("a/Game"), d.path().join("b/Game"));
        // Part of the game is on another disk.
        std::fs::create_dir_all(d.path().join("disk/bin")).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(other.join("bin")).unwrap();
        std::os::unix::fs::symlink(d.path().join("disk/bin"), game.join("bin")).unwrap();
        std::fs::write(game.join("bin/Game.exe"), "").unwrap();
        std::fs::write(other.join("bin/Game.exe"), "").unwrap();
        let here = |root: &Path, file: &str| is_here(std::process::id(), &format!("\"Z:{}\\bin\\{file}\" -x", root.display()).replace('/', "\\"), &game);
        assert_eq!((here(&game, "Game.exe"), here(&other, "Game.exe"), here(&other, "Gone.exe")), (Some(true), Some(false), None));
    }

    #[test]
    fn resolve_case_reuses_existing_names() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("UTILS/LOCALES")).unwrap();
        std::fs::write(d.path().join("UTILS/LOCALES/KO.PAK"), "").unwrap();
        assert_eq!(resolve_case(d.path(), "Utils\\locales\\ko.pak"), d.path().join("UTILS/LOCALES/KO.PAK"));
        assert_eq!(resolve_case(d.path(), "new\\File.dll"), d.path().join("new/File.dll"));
    }

    #[test]
    fn a_folder_the_file_list_spells_in_two_ways_is_made_once() {
        let d = tempfile::tempdir().unwrap();
        let file = |name: &str| [name.as_bytes(), &[0; 17], &3u32.to_be_bytes()].concat();
        let list = [&b"IN\x01\x10\0\0\0\0\0\x03"[..], &file("Utils\\a.dll"), &file("UTILS\\Locales\\b.pak"), &file("utils\\locales\\c.pak")].concat();
        let man = InstallManifest::parse(&list).unwrap();
        let choice = crate::config::InstallChoice { locale: "enUS".into(), speech: None, skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled: false };
        let game = crate::fresh::new_game("fenris", d.path(), "eu", None, &Default::default(), choice);
        let inst = Install { root: d.path().into(), info: Default::default() };
        let row = BuildInfoRow { branch: "eu".into(), active: true, build_key: String::new(), cdn_key: String::new(), install_key: None, cdn_path: String::new(), cdn_hosts: vec![], cdn_servers: vec![], tags: String::new(), version: String::new(), key_ring: None, product: "fenris".into() };
        let paths = || stale_files(&inst, &game, &man, &row).into_iter().map(|(p, _)| p).collect::<Vec<_>>();
        assert_eq!(paths(), ["Utils/a.dll", "Utils/Locales/b.pak", "Utils/Locales/c.pak"].map(|p| d.path().join(p)));
        std::fs::create_dir(d.path().join("UTILS")).unwrap();
        assert_eq!(paths()[0], d.path().join("UTILS/a.dll"), "one that is there keeps its name");
    }

    #[tokio::test]
    async fn a_manifest_the_game_has_is_not_downloaded() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        Storage::create(&data, "c:/x/Data/data").unwrap();
        let blob: &[u8] = b"BLTE\0\0\0\0Nlist";
        let key: Key = Md5::digest(blob).into();
        let mut up = Storage::open(&data).unwrap().begin_update().unwrap();
        up.append(&key, blob).unwrap();
        up.commit().unwrap();
        let storage = Storage::open(&data).unwrap();
        // Nothing answers there.
        let cdn = CdnClient::new(vec!["127.0.0.1:1".into()], "tpr/x".into());
        assert_eq!(fetch_manifest(&cdn, &key, &KeyRing::new(), Some(&storage)).await.unwrap(), b"list");
    }

    #[tokio::test]
    async fn a_damaged_manifest_is_downloaded_again() {
        use std::io::{Read, Write};
        let blocks: [&[u8]; 2] = [b"Nli", b"Nst"];
        let mut blob = [b"BLTE".as_slice(), &(12 + 2 * 24u32).to_be_bytes(), &[0x0f, 0, 0, 2]].concat();
        for b in blocks {
            blob.extend([3u32.to_be_bytes(), 2u32.to_be_bytes()].concat());
            blob.extend(Md5::digest(b));
        }
        // The key covers the header only.
        let key: Key = Md5::digest(&blob).into();
        blob.extend(blocks.concat());
        let mut damaged = blob.clone();
        *damaged.last_mut().unwrap() = b'x';

        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        Storage::create(&data, "c:/x/Data/data").unwrap();
        let mut up = Storage::open(&data).unwrap().begin_update().unwrap();
        up.append(&key, &damaged).unwrap();
        up.commit().unwrap();

        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = server.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let mut c = server.accept().unwrap().0;
            let _ = c.read(&mut [0; 4096]).unwrap();
            write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", blob.len()).unwrap();
            c.write_all(&blob).unwrap();
        });
        let cdn = CdnClient::new(vec![host], "tpr/x".into());
        assert_eq!(fetch_manifest(&cdn, &key, &KeyRing::new(), Some(&Storage::open(&data).unwrap())).await.unwrap(), b"list");
    }
}
