//! `Storage` (read side) and `Update` (append/commit side).

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::idx::{IdxEntry, IdxFile};
use crate::jenkins;
use crate::shmem::Shmem;
use crate::{bucket_of, Error, EKey};

const LOCAL_HEADER_LEN: usize = 30;
/// `reclaim` rewrites an archive when at least one part in this many is unused, so it copies at most four times what it frees.
// shortcut: what is spread thinner than that stays, punch holes into the archives where the filesystem can do it
const UNUSED_PART: u64 = 5;
/// Jenkins initval used by the data-file header checksum A.
const CHECKSUM_A_INIT: u32 = 0x3D6BE971;
/// Table used by the position-dependent data-file header checksum B.
const CHECKSUM_B_TABLE: [u32; 16] = [
    0x049396b8, 0x72a82a9b, 0xee626cca, 0x9917754f, 0x15de40b1, 0xf5a8a9b6, 0x421eac7e,
    0xa9d55c9a, 0x317fd40c, 0x04faf80d, 0x3d6be971, 0x52933cfd, 0x27f64b7d, 0xc6f5c11b,
    0xd5757e3a, 0x6c388745,
];

fn key9_of(ekey: &EKey) -> [u8; 9] {
    let mut k = [0u8; 9];
    k.copy_from_slice(&ekey[0..9]);
    k
}

/// A live storage view: data dir, parsed live `.idx` files, and the shmem.
pub struct Storage {
    data_dir: PathBuf,
    shmem: Shmem,
    live: Vec<IdxFile>,
    /// Every entry of the index was understood. If not, live data can look unused.
    complete: bool,
    /// Per-archive size cap for `Update`; defaults to 2^offset_bits (1 GiB).
    pub max_archive_size: u64,
}

impl Storage {
    /// Makes an empty storage in `data_dir`: a `shmem` naming `windows_path` and 16 empty `.idx` files.
    /// Refuses a directory that already holds one.
    pub fn create(data_dir: &Path, windows_path: &str) -> Result<(), Error> {
        std::fs::create_dir_all(data_dir)?;
        if data_dir.join("shmem").exists() {
            return Err(Error::Inconsistent("storage already exists".into()));
        }
        // Block type 5; the 0x154-byte header holds the Windows path of the data directory the game uses as its key.
        let mut shmem = vec![0u8; 0x150 + 12];
        shmem[0..4].copy_from_slice(&5u32.to_le_bytes());
        shmem[4..8].copy_from_slice(&0x154u32.to_le_bytes());
        let path = format!("Global\\{windows_path}");
        let path = path.as_bytes();
        if path.len() >= 0x100 {
            return Err(Error::Inconsistent("install path too long for shmem".into()));
        }
        shmem[8..8 + path.len()].copy_from_slice(path);
        for bucket in 0..16u8 {
            let idx = IdxFile {
                bucket,
                version: 0,
                entries: vec![],
                revision: 7,
                flags: 0,
                size_bytes: 4,
                offset_bytes: 5,
                key_bytes: 9,
                offset_bits: 30,
                archive_total_size_max: 0xff_c000_0000,
                tail: vec![],
            };
            std::fs::write(data_dir.join(format!("{bucket:02x}{:08x}.idx", 0)), idx.to_bytes())?;
        }
        std::fs::write(data_dir.join("shmem"), shmem)?;
        Ok(())
    }

    pub fn open(data_dir: &Path) -> Result<Self, Error> {
        let shmem_path = data_dir.join("shmem");
        let bytes = std::fs::read(&shmem_path)
            .map_err(|e| Error::Inconsistent(format!("read shmem: {e}")))?;
        let shmem = Shmem::parse(&bytes)?;
        let versions = shmem.versions();

        let mut live = Vec::with_capacity(16);
        let mut complete = true;
        for bucket in 0..16u8 {
            let version = versions[bucket as usize];
            let name = format!("{bucket:02x}{version:08x}.idx");
            let path = data_dir.join(&name);
            let bytes = std::fs::read(&path)
                .map_err(|e| Error::Inconsistent(format!("read {name}: {e}")))?;
            let mut idx = IdxFile::parse(&bytes)?;
            if idx.bucket != bucket {
                return Err(Error::Inconsistent(format!(
                    "{name}: bucket {} != {bucket}",
                    idx.bucket
                )));
            }
            idx.version = version;
            complete &= idx.merge_updates();
            live.push(idx);
        }

        // The per-archive cap is the offset field capacity (30 bits -> 1 GiB).
        let max_archive_size = 1u64 << live[0].offset_bits;
        Ok(Storage {
            data_dir: data_dir.to_path_buf(),
            shmem,
            live,
            complete,
            max_archive_size,
        })
    }

    fn find(&self, key9: &[u8; 9]) -> Option<&IdxEntry> {
        let idx = &self.live[bucket_of(key9) as usize];
        idx.entries
            .binary_search_by(|e| e.key.as_slice().cmp(key9.as_slice()))
            .ok()
            .map(|i| &idx.entries[i])
    }

    /// True when the 9-byte prefix of `ekey` is present.
    pub fn contains(&self, ekey: &EKey) -> bool {
        self.find(&key9_of(ekey)).is_some()
    }

    /// The index entry for `ekey`, by 9-byte prefix.
    pub fn locate(&self, ekey: &EKey) -> Option<IdxEntry> {
        self.find(&key9_of(ekey)).copied()
    }

    /// Reads the BLTE blob for `ekey` (local header stripped, ekey verified).
    pub fn read_blob(&self, ekey: &EKey) -> Result<Vec<u8>, Error> {
        let entry = self.locate(ekey).ok_or(Error::NotFound)?;
        let path = self
            .data_dir
            .join(format!("data.{:03}", entry.archive));
        let mut f = File::open(&path)?;
        f.seek(SeekFrom::Start(entry.offset as u64))?;

        let mut header = [0u8; LOCAL_HEADER_LEN];
        read_exact_or_truncated(&mut f, &mut header)?;
        // Local header stores the ekey byte-reversed; only the 9-byte prefix
        // is guaranteed meaningful in the journal.
        if !(0..9).all(|i| header[15 - i] == ekey[i]) {
            return Err(Error::Corrupt("local header ekey mismatch".into()));
        }
        let stored_size =
            u32::from_le_bytes([header[16], header[17], header[18], header[19]]);
        if stored_size != entry.size {
            return Err(Error::Corrupt("local header size mismatch".into()));
        }
        if entry.size < LOCAL_HEADER_LEN as u32 {
            return Err(Error::Corrupt("local header size underflow".into()));
        }
        let mut blob = vec![0u8; (entry.size - LOCAL_HEADER_LEN as u32) as usize];
        read_exact_or_truncated(&mut f, &mut blob)?;
        Ok(blob)
    }

    pub fn entry_count(&self) -> usize {
        self.live.iter().map(|i| i.entries.len()).sum()
    }

    pub fn begin_update(&self) -> Result<Update, Error> {
        Update::new(
            self.data_dir.clone(),
            self.shmem.clone(),
            self.live.clone(),
            self.max_archive_size,
        )
    }

    /// Gives back the disk space of the entries `keep` turns down: what is kept moves out of the archives that hold many
    /// of them, and those are deleted. One archive at a time is copied, then the index switched, then the archive deleted,
    /// so whatever interrupts it, every kept entry stays readable. The game must not run. `go_on` is asked before each
    /// archive is copied and before the index is switched, with the bytes freed so far and in the end. Returns the bytes freed.
    pub fn reclaim(data_dir: &Path, keep: &dyn Fn(&[u8; 9]) -> bool, go_on: &dyn Fn(u64, u64) -> bool) -> Result<u64, Error> {
        let todo = Self::wasteful(data_dir, keep)?;
        let total = todo.iter().map(|(kept, _, len)| len - kept).sum();
        let mut freed = 0;
        for (kept, archive, len) in todo {
            if !go_on(freed, total) {
                break;
            }
            let mut up = Self::open(data_dir)?.begin_update()?;
            match up.move_out(archive, keep) {
                // Copying takes a while: a game may have started meanwhile.
                Ok(()) if !go_on(freed, total) => {
                    up.abandon();
                    break;
                }
                // One that ran and ended meanwhile.
                Ok(()) if Shmem::parse(&std::fs::read(data_dir.join("shmem"))?)? != up.shmem => {
                    up.abandon();
                    return Err(std::io::Error::other("the game was running meanwhile; try again").into());
                }
                Ok(()) => {}
                Err(e) => {
                    up.abandon();
                    match e {
                        Error::Io(_) => return Err(e),
                        // Something in it is damaged: it stays as it is.
                        _ => continue,
                    }
                }
            }
            up.commit()?;
            std::fs::remove_file(data_dir.join(format!("data.{archive:03}")))?;
            freed += len - kept;
        }
        Ok(freed)
    }

    /// What `reclaim` would free, in bytes.
    pub fn reclaimable(data_dir: &Path, keep: &dyn Fn(&[u8; 9]) -> bool) -> Result<u64, Error> {
        Ok(Self::wasteful(data_dir, keep)?.iter().map(|(kept, _, len)| len - kept).sum())
    }

    /// The archives worth rewriting: the bytes to keep of each, its number and its size. The emptiest come first, as
    /// their copies need the least space.
    fn wasteful(data_dir: &Path, keep: &dyn Fn(&[u8; 9]) -> bool) -> Result<Vec<(u64, u32, u64)>, Error> {
        let storage = Self::open(data_dir)?;
        if !storage.complete {
            return Err(Error::Inconsistent("part of the list of stored data is not readable, so nothing is deleted from it".into()));
        }
        let mut kept: HashMap<u32, u64> = HashMap::new();
        for e in storage.live.iter().flat_map(|i| &i.entries).filter(|e| keep(&e.key)) {
            *kept.entry(e.archive.into()).or_default() += u64::from(e.size);
        }
        let mut todo: Vec<(u64, u32, u64)> = data_files(data_dir)
            .map(|(n, len)| (kept.get(&n).copied().unwrap_or(0), n, len))
            .filter(|(kept, _, len)| len > kept && (len - kept) * UNUSED_PART >= *len)
            .collect();
        todo.sort_unstable();
        Ok(todo)
    }
}

fn read_exact_or_truncated(f: &mut File, buf: &mut [u8]) -> Result<(), Error> {
    match f.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Err(Error::Truncated),
        Err(e) => Err(Error::Io(e)),
    }
}

/// An in-progress batch of appends. Data is written to `data.NNN` immediately;
/// `commit` publishes it by writing new `.idx` files and updating `shmem`.
pub struct Update {
    data_dir: PathBuf,
    shmem: Shmem,
    live: Vec<IdxFile>,
    /// Per-archive size cap; overridable for tests.
    pub max_archive_size: u64,
    current_archive: u32,
    current_size: u64,
    pending: Vec<Vec<IdxEntry>>,
    seen: std::collections::HashSet<[u8; 9]>,
    touched: [bool; 16],
    data_files_written: BTreeSet<u32>,
    /// The archive appended to first, and its size before.
    start: (u32, u64),
}

impl Update {
    fn new(
        data_dir: PathBuf,
        shmem: Shmem,
        live: Vec<IdxFile>,
        max_archive_size: u64,
    ) -> Result<Self, Error> {
        let (current_archive, current_size) = highest_data_file(&data_dir);
        Ok(Update {
            data_dir,
            shmem,
            live,
            max_archive_size,
            current_archive,
            current_size,
            pending: vec![Vec::new(); 16],
            seen: std::collections::HashSet::new(),
            touched: [false; 16],
            data_files_written: BTreeSet::new(),
            start: (current_archive, current_size),
        })
    }

    pub fn append(&mut self, ekey: &EKey, blob: &[u8]) -> Result<(), Error> {
        let key9 = key9_of(ekey);
        let bucket = bucket_of(&key9) as usize;

        // Skip duplicates: already in the live journal or already appended.
        let in_live = self.live[bucket]
            .entries
            .binary_search_by(|e| e.key.as_slice().cmp(key9.as_slice()))
            .is_ok();
        if in_live || self.seen.contains(&key9) {
            return Ok(());
        }

        self.seen.insert(key9);
        self.write_entry(key9, local_header(ekey, blob), blob)
    }

    /// Writes an entry behind the last one. `header` still lacks its checksums, which depend on the place.
    fn write_entry(&mut self, key9: [u8; 9], header: [u8; LOCAL_HEADER_LEN], blob: &[u8]) -> Result<(), Error> {
        let bucket = bucket_of(&key9) as usize;
        let entry_size = LOCAL_HEADER_LEN as u64 + blob.len() as u64;
        if entry_size > self.max_archive_size {
            return Err(Error::Invalid("blob larger than one archive".into()));
        }
        if entry_size >= (1u64 << 30) {
            return Err(Error::Invalid("blob offset would overflow 30 bits".into()));
        }

        if self.current_size + entry_size > self.max_archive_size {
            self.roll_over()?;
        }
        let archive = self.current_archive as u16;
        let offset = self.current_size as u32;

        let path = self
            .data_dir
            .join(format!("data.{:03}", self.current_archive));
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        // Before writing: a full disk leaves a part of it, which `abandon` takes back.
        self.data_files_written.insert(self.current_archive);
        f.seek(SeekFrom::Start(offset as u64))?;
        f.write_all(&seal_header(header, archive, offset))?;
        f.write_all(blob)?;

        self.current_size += entry_size;
        self.pending[bucket].push(IdxEntry {
            key: key9,
            archive,
            offset,
            size: entry_size as u32,
        });
        self.touched[bucket] = true;
        Ok(())
    }

    /// Copies the entries of `archive` that `keep` names to the end of the storage and drops the others from the index.
    fn move_out(&mut self, archive: u32, keep: &dyn Fn(&[u8; 9]) -> bool) -> Result<(), Error> {
        // Into an archive of its own: a game that starts meanwhile may add to the current one.
        self.roll_over()?;
        let mut entries: Vec<IdxEntry> = vec![];
        for (idx, touched) in self.live.iter_mut().zip(&mut self.touched) {
            let before = idx.entries.len();
            idx.entries.retain(|e| {
                let here = u32::from(e.archive) == archive;
                if here && keep(&e.key) {
                    entries.push(*e);
                }
                !here
            });
            *touched |= idx.entries.len() != before;
        }
        entries.sort_unstable_by_key(|e| e.offset);
        let Some(last) = entries.last() else {
            // Also with nothing in the index: `commit` then clears the table of free space, which may name this archive.
            self.touched[0] = true;
            return Ok(());
        };
        let from = File::open(self.data_dir.join(format!("data.{archive:03}")))?;
        if from.metadata()?.len() < u64::from(last.offset) + u64::from(last.size) {
            return Err(Error::Truncated);
        }
        for e in entries {
            let mut entry = vec![0u8; e.size as usize];
            from.read_exact_at(&mut entry, e.offset.into())?;
            let Some((header, blob)) = entry.split_first_chunk::<LOCAL_HEADER_LEN>() else { return Err(Error::Truncated) };
            if !(0..9).all(|i| header[15 - i] == e.key[i]) || header[16..20] != e.size.to_le_bytes() {
                return Err(Error::Corrupt("local header does not match the index".into()));
            }
            self.write_entry(e.key, *header, blob)?;
        }
        // Not left to `commit`: it takes a while, and whether a game runs is asked after it.
        for n in &self.data_files_written {
            File::open(self.data_dir.join(format!("data.{n:03}")))?.sync_all()?;
        }
        Ok(())
    }

    /// Takes back what was written; the index still says what it did before.
    fn abandon(self) {
        for n in self.data_files_written {
            let path = self.data_dir.join(format!("data.{n:03}"));
            let _ = if n == self.start.0 {
                OpenOptions::new().write(true).open(&path).and_then(|f| f.set_len(self.start.1))
            } else {
                std::fs::remove_file(&path)
            };
        }
    }

    fn roll_over(&mut self) -> Result<(), Error> {
        let mut referenced: BTreeSet<u32> = self
            .live
            .iter()
            .flat_map(|i| i.entries.iter().map(|e| e.archive as u32))
            .collect();
        for bucket in &self.pending {
            for e in bucket {
                referenced.insert(e.archive as u32);
            }
        }
        // The index has 10 bits for the number. Deleted archives leave numbers to use again.
        let free = |n: &u32| !referenced.contains(n) && !self.data_dir.join(format!("data.{n:03}")).exists();
        let n = (self.current_archive + 1..0x400).chain(0..self.current_archive).find(free);
        self.current_archive = n.ok_or_else(|| Error::Invalid("the storage has no room for another archive".into()))?;
        self.current_size = 0;
        Ok(())
    }

    /// Crash-safety order: fsync the appended data, write the new `.idx`
    /// files, atomically publish them by rewriting `shmem` (temp + rename),
    /// and only then delete the superseded `.idx` files — a crash before the
    /// shmem rename leaves the old indexes live, a crash after leaves orphaned
    /// old indexes that the next open ignores.
    pub fn commit(self) -> Result<(), Error> {
        // fsync every data archive we appended to.
        for archive in &self.data_files_written {
            let path = self.data_dir.join(format!("data.{archive:03}"));
            File::open(&path)?.sync_all()?;
        }

        let mut new_versions = self.shmem.versions();
        let mut superseded: Vec<(u8, u32)> = Vec::new();

        // Write a fresh idx (version+1) for each touched bucket.
        for bucket in 0..16usize {
            if !self.touched[bucket] {
                continue;
            }
            let old_version = new_versions[bucket];
            let new_version = old_version + 1;
            let mut idx = self.live[bucket].clone();
            let mut entries = std::mem::take(&mut idx.entries);
            entries.extend(self.pending[bucket].iter().copied());
            entries.sort_by_key(|a| a.key);
            idx.entries = entries;
            idx.version = new_version;
            let name = format!("{bucket:02x}{new_version:08x}.idx");
            let path = self.data_dir.join(&name);
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)?;
            f.write_all(&idx.to_bytes())?;
            f.sync_all()?;

            new_versions[bucket] = new_version;
            superseded.push((bucket as u8, old_version));
        }

        // Publish the new versions atomically.
        if !superseded.is_empty() {
            let mut shmem = self.shmem;
            shmem.set_versions(new_versions);
            shmem.clear_free_space();
            let tmp = self.data_dir.join("shmem.tmp");
            {
                let mut f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&tmp)?;
                f.write_all(&shmem.to_bytes())?;
                f.sync_all()?;
            }
            std::fs::rename(&tmp, self.data_dir.join("shmem"))?;
            sync_dir(&self.data_dir);
        }

        // Now drop the superseded idx files.
        for (bucket, old_version) in superseded {
            let name = format!("{bucket:02x}{old_version:08x}.idx");
            let _ = std::fs::remove_file(self.data_dir.join(name));
        }
        sync_dir(&self.data_dir);

        Ok(())
    }
}

/// Best-effort directory fsync so the rename/removes above are durable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// The `data.NNN` files: number and size on disk.
fn data_files(data_dir: &Path) -> impl Iterator<Item = (u32, u64)> {
    std::fs::read_dir(data_dir).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name();
        let n = name.to_str()?.strip_prefix("data.").filter(|n| (3..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))?;
        Some((n.parse().ok()?, e.metadata().map(|m| m.len()).unwrap_or(0)))
    })
}

/// Highest existing `data.NNN` file number and its size on disk.
fn highest_data_file(data_dir: &Path) -> (u32, u64) {
    data_files(data_dir).max().unwrap_or((0, 0))
}

/// Builds the 30-byte local header preceding each BLTE blob, without its checksums.
fn local_header(ekey: &EKey, blob: &[u8]) -> [u8; 30] {
    let total = LOCAL_HEADER_LEN as u32 + blob.len() as u32;
    let mut h = [0u8; 30];
    // Ekey, byte-reversed.
    for i in 0..16 {
        h[i] = ekey[15 - i];
    }
    h[16..20].copy_from_slice(&total.to_le_bytes());
    // field_14/field_15 = 0 for a blob with data.
    h
}

/// Fills in the checksums of a local header for its place.
fn seal_header(mut h: [u8; 30], archive: u16, offset: u32) -> [u8; 30] {
    let csa = jenkins::hashlittle(&h[0..22], CHECKSUM_A_INIT);
    h[22..26].copy_from_slice(&csa.to_le_bytes());
    let csb = checksum_b(&h[0..26], archive, offset);
    h[26..30].copy_from_slice(&csb.to_le_bytes());
    h
}

/// Position-dependent checksum B (see wowdev.wiki CASC "data header").
fn checksum_b(header: &[u8], archive: u16, archive_offset: u32) -> u32 {
    let offset = (archive_offset & 0x3fff_ffff) | (((archive & 3) as u32) << 30);
    let encoded_offset = CHECKSUM_B_TABLE[((offset.wrapping_add(0x1e)) & 0xf) as usize]
        ^ offset.wrapping_add(0x1e);
    let mut hashed_header = [0u8; 4];
    for i in 0..0x1a {
        hashed_header[(i + offset as usize) & 3] ^= header[i];
    }
    let eo = encoded_offset.to_le_bytes();
    let mut cb = [0u8; 4];
    for (j, out) in cb.iter_mut().enumerate() {
        let i = j + 0x1a + offset as usize;
        *out = hashed_header[i & 3] ^ eo[i & 3];
    }
    u32::from_le_bytes(cb)
}

#[cfg(test)]
mod header_tests {
    use super::*;

    // Rebuilding the local header must reproduce what the real game wrote, checksums included.
    #[test]
    fn rebuilt_headers_match_real_ones() {
        let dir = std::env::var("BNET_CLIENT_CASC_FIXTURE").unwrap_or_else(|_| "/tmp/casc-fixture".into());
        let data = Path::new(&dir).join("Data/data");
        if !data.exists() {
            eprintln!("skipping: fixture missing");
            return;
        }
        let st = Storage::open(&data).unwrap();
        let mut checked = 0;
        for idx in &st.live {
            for e in idx.entries.iter().filter(|e| e.archive <= 2 && u64::from(e.offset) + u64::from(e.size) < 16 << 20).take(200) {
                let mut f = File::open(data.join(format!("data.{:03}", e.archive))).unwrap();
                f.seek(SeekFrom::Start(u64::from(e.offset))).unwrap();
                let mut real = [0u8; LOCAL_HEADER_LEN];
                f.read_exact(&mut real).unwrap();
                // Entries with non-zero flags are special records we never write.
                if real[20] != 0 || real[21] != 0 {
                    continue;
                }
                let mut ekey = [0u8; 16];
                for i in 0..16 {
                    ekey[i] = real[15 - i];
                }
                let mut blob = vec![0u8; e.size as usize - LOCAL_HEADER_LEN];
                f.read_exact(&mut blob).unwrap();
                assert_eq!(seal_header(local_header(&ekey, &blob), e.archive, e.offset), real, "archive {} offset {}", e.archive, e.offset);
                checked += 1;
            }
        }
        assert!(checked > 100, "only {checked} headers checked");
    }
}

#[cfg(test)]
mod update_section_tests {
    use super::*;

    /// A change as the game adds it behind the sorted entries.
    fn change(e: &IdxEntry, status: u8) -> [u8; 24] {
        let mut u = [0; 24];
        u[4..13].copy_from_slice(&e.key);
        u[13..18].copy_from_slice(&((u64::from(e.archive) << 30) | u64::from(e.offset)).to_be_bytes()[3..]);
        u[18..22].copy_from_slice(&e.size.to_le_bytes());
        u[22] = status;
        let hash = jenkins::hashlittle(&u[4..23], 0) | 0x8000_0000;
        u[..4].copy_from_slice(&hash.to_le_bytes());
        u
    }

    /// Rewrites every index file: `status` says of each entry whether it becomes a change, and of what kind.
    fn move_to_changes(dir: &Path, status: &dyn Fn(&IdxEntry) -> Option<u8>) {
        for bucket in 0..16 {
            let version = Storage::open(dir).unwrap().shmem.versions()[bucket];
            let path = dir.join(format!("{bucket:02x}{version:08x}.idx"));
            let mut idx = IdxFile::parse(&std::fs::read(&path).unwrap()).unwrap();
            let changes: Vec<_> = idx.entries.iter().filter_map(|e| Some(change(e, status(e)?))).collect();
            idx.entries.retain(|e| status(e).is_none());
            let end = 0x28 + idx.entries.len() * crate::idx::ENTRY_SIZE;
            idx.tail = vec![0; end.next_multiple_of(0x10000) - end];
            for page in changes.chunks(21) {
                idx.tail.extend(page.concat());
                idx.tail.resize((end + idx.tail.len()).next_multiple_of(0x200) - end, 0);
            }
            std::fs::write(&path, idx.to_bytes()).unwrap();
        }
    }

    #[test]
    fn the_games_latest_changes_count() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        Storage::create(dir, "c:/x/Data/data").unwrap();
        // Twenty in each of the archives 0 and 1.
        let blobs: Vec<(EKey, Vec<u8>)> = (0..40u8).map(|n| (std::array::from_fn(|i| n.wrapping_mul(i as u8 * 2 + 7) ^ i as u8), vec![n; 70])).collect();
        let mut up = Storage::open(dir).unwrap().begin_update().unwrap();
        up.max_archive_size = 2000;
        blobs.iter().for_each(|(k, b)| up.append(k, b).unwrap());
        up.commit().unwrap();
        // All of archive 1 is in the unsorted part only.
        move_to_changes(dir, &|e| (e.archive == 1).then_some(1));

        let readable = || {
            let st = Storage::open(dir).unwrap();
            blobs.iter().filter(|(k, b)| st.read_blob(k).is_ok_and(|r| r == *b)).count()
        };
        assert_eq!(readable(), 40);
        assert_eq!(Storage::reclaimable(dir, &|_| true).unwrap(), 0, "all of it is live");
        // Archive 0 is worth rewriting, 1 is not. The rewritten index loses nothing.
        let keep = |k: &[u8; 9]| blobs[10..].iter().any(|(e, _)| key9_of(e) == *k);
        assert_eq!(Storage::reclaim(dir, &keep, &|_, _| true).unwrap(), 1000);
        assert_eq!(readable(), 30);

        // Something else there: nothing may be deleted, and the storage still works.
        let version = Storage::open(dir).unwrap().shmem.versions()[0];
        let path = dir.join(format!("00{version:08x}.idx"));
        let mut idx = std::fs::read(&path).unwrap();
        idx[0x18000] = 1;
        std::fs::write(&path, idx).unwrap();
        assert!(Storage::reclaim(dir, &keep, &|_, _| true).is_err());
        assert_eq!(readable(), 30);
    }
}
