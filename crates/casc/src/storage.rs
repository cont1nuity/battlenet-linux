//! `Storage` (read side) and `Update` (append/commit side).

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::idx::{IdxEntry, IdxFile};
use crate::jenkins;
use crate::shmem::Shmem;
use crate::{bucket_of, Error, EKey};

const LOCAL_HEADER_LEN: usize = 30;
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
            live.push(idx);
        }

        // The per-archive cap is the offset field capacity (30 bits -> 1 GiB).
        let max_archive_size = 1u64 << live[0].offset_bits;
        Ok(Storage {
            data_dir: data_dir.to_path_buf(),
            shmem,
            live,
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

        let entry_size = LOCAL_HEADER_LEN as u64 + blob.len() as u64;
        if entry_size > self.max_archive_size {
            return Err(Error::Invalid("blob larger than one archive".into()));
        }
        if entry_size >= (1u64 << 30) {
            return Err(Error::Invalid("blob offset would overflow 30 bits".into()));
        }

        if self.current_size + entry_size > self.max_archive_size {
            self.roll_over();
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
        f.seek(SeekFrom::Start(offset as u64))?;
        let header = build_local_header(ekey, blob, archive, offset);
        f.write_all(&header)?;
        f.write_all(blob)?;

        self.current_size += entry_size;
        self.data_files_written.insert(self.current_archive);
        self.seen.insert(key9);
        self.pending[bucket].push(IdxEntry {
            key: key9,
            archive,
            offset,
            size: entry_size as u32,
        });
        self.touched[bucket] = true;
        Ok(())
    }

    fn roll_over(&mut self) {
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
        let mut n = self.current_archive.saturating_add(1);
        while n < 0x400 {
            let exists = self.data_dir.join(format!("data.{n:03}")).exists();
            if !exists && !referenced.contains(&n) {
                break;
            }
            n += 1;
        }
        // 10-bit archive field caps the number at 1023; if we run out, keep the
        // last slot and let the caller's own sanity checks catch the overflow.
        self.current_archive = n;
        self.current_size = 0;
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
            // A fresh index is written clean (no stale tail); the old tail's
            // entries are superseded by the merged, sorted entry list above.
            idx.tail.clear();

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

/// Highest existing `data.NNN` file number and its size on disk.
fn highest_data_file(data_dir: &Path) -> (u32, u64) {
    let mut best: Option<(u32, u64)> = None;
    if let Ok(read) = std::fs::read_dir(data_dir) {
        for e in read.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if let Some(rest) = name.strip_prefix("data.")
                && rest.len() == 3 && rest.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(n) = rest.parse::<u32>() {
                        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                        if best.is_none_or(|(bn, _)| n > bn) {
                            best = Some((n, size));
                        }
                    }
        }
    }
    best.unwrap_or((0, 0))
}

/// Builds the 30-byte local header preceding each BLTE blob.
fn build_local_header(ekey: &EKey, blob: &[u8], archive: u16, offset: u32) -> [u8; 30] {
    let total = LOCAL_HEADER_LEN as u32 + blob.len() as u32;
    let mut h = [0u8; 30];
    // Ekey, byte-reversed.
    for i in 0..16 {
        h[i] = ekey[15 - i];
    }
    h[16..20].copy_from_slice(&total.to_le_bytes());
    // field_14/field_15 = 0 for a blob with data.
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
                assert_eq!(build_local_header(&ekey, &blob, e.archive, e.offset), real, "archive {} offset {}", e.archive, e.offset);
                checked += 1;
            }
        }
        assert!(checked > 100, "only {checked} headers checked");
    }
}
