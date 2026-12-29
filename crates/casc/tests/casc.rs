//! Integration tests: synthetic (always run) and fixture-gated (skip when the
//! real-data fixture is absent).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bnet_casc::{bucket_of, IdxFile, Shmem, Storage, EKey};

use md5::Digest as _;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn fixture_data_dir() -> Option<PathBuf> {
    let p = std::env::var("BNET_CLIENT_CASC_FIXTURE").unwrap_or_else(|_| "/tmp/casc-fixture".into());
    let p = PathBuf::from(p).join("Data").join("data");
    if p.join("shmem").is_file() {
        Some(p)
    } else {
        None
    }
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

fn write_empty_idx(dir: &Path, bucket: u8, version: u32) {
    let idx = IdxFile {
        bucket,
        version,
        entries: Vec::new(),
        revision: 7,
        flags: 0,
        size_bytes: 4,
        offset_bytes: 5,
        key_bytes: 9,
        offset_bits: 30,
        archive_total_size_max: 0,
        tail: Vec::new(),
    };
    std::fs::write(dir.join(format!("{bucket:02x}{version:08x}.idx")), idx.to_bytes()).unwrap();
}

fn make_synthetic_storage(dir: &Path) {
    let mut shmem = vec![0u8; 0x5000];
    shmem[0..4].copy_from_slice(&4u32.to_le_bytes());
    shmem[4..8].copy_from_slice(&0x154u32.to_le_bytes());
    std::fs::write(dir.join("shmem"), &shmem).unwrap();
    for bucket in 0..16u8 {
        write_empty_idx(dir, bucket, 0);
    }
}

/// Deterministic pseudo-random bytes for synthetic keys and blobs (splitmix64;
/// unlike a plain LCG its low bytes do not repeat over short spans).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn ekey(&mut self) -> EKey {
        let mut k = [0u8; 16];
        for b in k.iter_mut() {
            *b = self.next() as u8;
        }
        k
    }
    fn blob(&mut self, len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        for b in v.iter_mut() {
            *b = self.next() as u8;
        }
        v
    }
}

// ---------------------------------------------------------------------------
// Synthetic tests (always run)
// ---------------------------------------------------------------------------

#[test]
fn bucket_of_basics() {
    // The xor-and-fold function is stable and must always land in 0..16.
    for i in 0..=255u8 {
        let key = [i; 9];
        assert!(bucket_of(&key) < 16);
    }
    // Known spread: differing keys may map to differing buckets.
    let a = [0u8; 9];
    let mut b = [0u8; 9];
    b[0] = 1;
    assert_ne!(bucket_of(&a), bucket_of(&b));
}

#[test]
fn shmem_roundtrip() {
    let mut bytes = vec![0u8; 0x5000];
    bytes[0..4].copy_from_slice(&5u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&0x154u32.to_le_bytes());
    for i in 0..16 {
        bytes[0x110 + i * 4..0x114 + i * 4].copy_from_slice(&(100 + i as u32).to_le_bytes());
    }
    let mut shmem = Shmem::parse(&bytes).unwrap();
    let v = shmem.versions();
    for (i, ver) in v.iter().enumerate() {
        assert_eq!(*ver, 100 + i as u32);
    }
    // Round trip is the identity.
    assert_eq!(shmem.to_bytes(), bytes);
    // set_versions only mutates the 16 words.
    let mut v2 = v;
    v2[3] = 999;
    shmem.set_versions(v2);
    let out = shmem.to_bytes();
    assert_eq!(&out[0x11c..0x120], &999u32.to_le_bytes());
    for i in 0..16 {
        if i != 3 {
            assert_eq!(&out[0x110 + i * 4..0x114 + i * 4], &v[i].to_le_bytes());
        }
    }
    // Everything outside the version table is untouched.
    assert_eq!(&out[..0x110], &bytes[..0x110]);
    assert_eq!(&out[0x150..], &bytes[0x150..]);
}

#[test]
fn idx_roundtrip_synthetic() {
    let dir = tempfile::tempdir().unwrap();
    write_empty_idx(dir.path(), 0, 0);
    let bytes = std::fs::read(dir.path().join("0000000000.idx")).unwrap();
    assert_eq!(bytes.len(), 0x20_0000);
    let idx = IdxFile::parse(&bytes).unwrap();
    assert_eq!(idx.bucket, 0);
    assert!(idx.entries.is_empty());
    assert_eq!(idx.to_bytes(), bytes);
}

#[test]
fn synthetic_append_read_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    make_synthetic_storage(dir.path());
    let storage = Storage::open(dir.path()).unwrap();
    assert_eq!(storage.entry_count(), 0);

    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut blobs = Vec::new();
    let mut buckets = BTreeSet::new();
    for _ in 0..3 {
        let ekey = rng.ekey();
        let blob = rng.blob(64);
        buckets.insert(bucket_of(&ekey[0..9].try_into().unwrap()));
        blobs.push((ekey, blob));
    }
    assert_eq!(buckets.len(), 3, "synthetic keys should hit 3 buckets");

    let mut up = storage.begin_update().unwrap();
    for (ekey, blob) in &blobs {
        up.append(ekey, blob).unwrap();
    }
    // Duplicates are skipped.
    up.append(&blobs[0].0, &blobs[0].1).unwrap();
    up.commit().unwrap();

    let storage = Storage::open(dir.path()).unwrap();
    assert_eq!(storage.entry_count(), 3);
    for (ekey, blob) in &blobs {
        assert!(storage.contains(ekey));
        let entry = storage.locate(ekey).unwrap();
        assert_eq!(&entry.key, &ekey[0..9]);
        assert_eq!(&storage.read_blob(ekey).unwrap(), blob);
    }
}

#[test]
fn synthetic_rollover_tiny_max() {
    let dir = tempfile::tempdir().unwrap();
    make_synthetic_storage(dir.path());
    let storage = Storage::open(dir.path()).unwrap();

    let mut rng = Rng(0xfeed_face_cafe_beef);
    let blobs: Vec<(EKey, Vec<u8>)> = (0..3)
        .map(|_| {
            let ekey = rng.ekey();
            let blob = rng.blob(60); // 30 + 60 = 90 bytes per record
            (ekey, blob)
        })
        .collect();

    let mut up = storage.begin_update().unwrap();
    up.max_archive_size = 100;
    for (ekey, blob) in &blobs {
        up.append(ekey, blob).unwrap();
    }
    up.commit().unwrap();

    let storage = Storage::open(dir.path()).unwrap();
    let mut archives = BTreeSet::new();
    for (ekey, blob) in &blobs {
        let entry = storage.locate(ekey).unwrap();
        archives.insert(entry.archive);
        assert_eq!(&storage.read_blob(ekey).unwrap(), blob);
    }
    assert_eq!(archives.len(), 3, "each record should land in its own archive");
}

/// Appends `blobs`, a new archive after every `per_archive` bytes.
fn append_all(dir: &Path, blobs: &[(EKey, Vec<u8>)], per_archive: u64) {
    let mut up = Storage::open(dir).unwrap().begin_update().unwrap();
    up.max_archive_size = per_archive;
    for (ekey, blob) in blobs {
        up.append(ekey, blob).unwrap();
    }
    up.commit().unwrap();
}

fn some_blobs(seed: u64, n: usize) -> Vec<(EKey, Vec<u8>)> {
    let mut rng = Rng(seed);
    (0..n).map(|_| (rng.ekey(), rng.blob(70))).collect() // 30 + 70 = 100 bytes per record
}

fn archives(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    names.filter(|n| n.starts_with("data.")).collect::<BTreeSet<_>>().into_iter().collect()
}

#[test]
fn reclaim_moves_what_is_kept_and_deletes_the_archives() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    make_synthetic_storage(dir);
    let mut shmem = std::fs::read(dir.join("shmem")).unwrap();
    shmem[0x108..0x10c].copy_from_slice(&0x2ab8u32.to_le_bytes());
    shmem[0x10c..0x110].copy_from_slice(&0x1000u32.to_le_bytes());
    shmem[0x1000..0x1000 + 0x2ab8].fill(7);
    shmem[0x1000..0x1004].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(dir.join("shmem"), &shmem).unwrap();

    // Ten in each of the archives 0 to 2: 0 keeps nine, 1 none, 2 five.
    let blobs = some_blobs(1, 30);
    append_all(dir, &blobs, 1000);
    assert_eq!(archives(dir), ["data.000", "data.001", "data.002"]);
    let kept = [&blobs[..9], &blobs[20..25]].concat();
    let keep = |k: &[u8; 9]| kept.iter().any(|(ekey, _)| ekey[..9] == k[..]);

    assert_eq!(Storage::reclaimable(dir, &keep).unwrap(), 1500);
    assert_eq!(Storage::reclaim(dir, &keep, &|_, _| false).unwrap(), 0);
    assert_eq!(archives(dir).len(), 3, "it was told to stop");

    // Told so while it copied, it takes the copy back.
    let asked = std::cell::Cell::new(0);
    let index = || std::fs::read(dir.join("shmem")).unwrap();
    let before = index();
    assert_eq!(Storage::reclaim(dir, &|k| keep(k) || blobs[10].0[..9] == k[..], &|_, _| asked.replace(asked.get() + 1) == 0).unwrap(), 0);
    assert_eq!((archives(dir).len(), index() == before), (3, true));

    let steps = std::cell::RefCell::new(vec![]);
    let go_on = |done, total| {
        steps.borrow_mut().push((done, total));
        true
    };
    assert_eq!(Storage::reclaim(dir, &keep, &go_on).unwrap(), 1500);
    assert_eq!(steps.take(), [(0, 1500), (0, 1500), (1000, 1500), (1000, 1500)]);
    assert_eq!(archives(dir), ["data.000", "data.003"]);
    let storage = Storage::open(dir).unwrap();
    for (ekey, blob) in &kept {
        assert_eq!(&storage.read_blob(ekey).unwrap(), blob);
    }
    assert!(storage.contains(&blobs[9].0), "it still has its data");
    assert!(blobs[10..20].iter().chain(&blobs[25..]).all(|(ekey, _)| !storage.contains(ekey)));
    let shmem = std::fs::read(dir.join("shmem")).unwrap();
    assert_eq!(shmem[0x1000..0x1004], 1u32.to_le_bytes());
    assert!(shmem[0x1004..0x1000 + 0x2ab8].iter().all(|b| *b == 0), "nobody may write where the table said");

    // Moved entries look like ones that were written to that place.
    let other = tempfile::tempdir().unwrap();
    make_synthetic_storage(other.path());
    std::fs::write(other.path().join("data.003"), "").unwrap();
    append_all(other.path(), &blobs[20..25], 1000);
    assert_eq!(std::fs::read(dir.join("data.003")).unwrap(), std::fs::read(other.path().join("data.003")).unwrap());

    assert_eq!(Storage::reclaim(dir, &keep, &|_, _| true).unwrap(), 0, "nothing is left to do");

    // Also when the index has nothing of the archive that goes.
    let mut full = shmem;
    full[0x1004..0x1000 + 0x2ab8].fill(7);
    std::fs::write(dir.join("shmem"), &full).unwrap();
    std::fs::write(dir.join("data.001"), [0; 1000]).unwrap();
    assert_eq!(Storage::reclaim(dir, &keep, &|_, _| true).unwrap(), 1000);
    assert!(std::fs::read(dir.join("shmem")).unwrap()[0x1004..0x1000 + 0x2ab8].iter().all(|b| *b == 0));
    let storage = Storage::open(dir).unwrap();
    assert!(kept.iter().all(|(ekey, blob)| &storage.read_blob(ekey).unwrap() == blob));
}

#[test]
fn reclaim_leaves_a_damaged_archive_alone() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    make_synthetic_storage(dir);
    let blobs = some_blobs(2, 20);
    append_all(dir, &blobs, 1000);
    let mut damaged = std::fs::read(dir.join("data.000")).unwrap();
    damaged[400..416].fill(0);
    std::fs::write(dir.join("data.000"), &damaged).unwrap();

    // Five of each stay, the damaged one among them.
    let kept = [&blobs[..5], &blobs[10..15]].concat();
    let keep = |k: &[u8; 9]| kept.iter().any(|(ekey, _)| ekey[..9] == k[..]);
    assert_eq!(Storage::reclaim(dir, &keep, &|_, _| true).unwrap(), 500);
    assert_eq!(archives(dir), ["data.000", "data.002"]);
    assert_eq!(std::fs::read(dir.join("data.000")).unwrap(), damaged);
    assert_eq!(std::fs::metadata(dir.join("data.002")).unwrap().len(), 500);
    let storage = Storage::open(dir).unwrap();
    for (ekey, blob) in kept.iter().filter(|(ekey, _)| *ekey != blobs[4].0) {
        assert_eq!(&storage.read_blob(ekey).unwrap(), blob);
    }
}

#[test]
fn a_full_storage_uses_free_numbers_again() {
    let dir = tempfile::tempdir().unwrap();
    make_synthetic_storage(dir.path());
    std::fs::write(dir.path().join("data.1023"), [0; 1000]).unwrap();
    std::fs::write(dir.path().join("data.000"), "").unwrap();
    let blobs = some_blobs(3, 1);
    append_all(dir.path(), &blobs, 1000);
    let storage = Storage::open(dir.path()).unwrap();
    assert_eq!(storage.locate(&blobs[0].0).unwrap().archive, 1);
    assert_eq!(storage.read_blob(&blobs[0].0).unwrap(), blobs[0].1);
}

// ---------------------------------------------------------------------------
// Fixture-gated tests (skip when the fixture is missing)
// ---------------------------------------------------------------------------

#[test]
fn fixture_idx_roundtrip_all() {
    let Some(fixture) = fixture_data_dir() else {
        eprintln!("skipping: fixture missing");
        return;
    };
    let mut checked = 0;
    for entry in std::fs::read_dir(&fixture).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".idx") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).unwrap();
        let idx = IdxFile::parse(&bytes).unwrap();
        assert_eq!(idx.to_bytes(), bytes, "roundtrip mismatch for {name}");
        checked += 1;
    }
    assert!(checked >= 32, "expected all 32 idx files, got {checked}");
}

#[test]
fn fixture_updates_are_understood() {
    let Some(fixture) = fixture_data_dir() else {
        eprintln!("skipping: fixture missing");
        return;
    };
    let versions = Shmem::parse(&std::fs::read(fixture.join("shmem")).unwrap()).unwrap().versions();
    for (bucket, version) in versions.iter().enumerate() {
        let name = format!("{bucket:02x}{version:08x}.idx");
        let mut idx = IdxFile::parse(&std::fs::read(fixture.join(&name)).unwrap()).unwrap();
        let sorted = idx.entries.len();
        assert!(idx.merge_updates(), "{name}");
        eprintln!("{name}: {sorted} sorted entries, {} with the changes", idx.entries.len());
    }
}

#[test]
fn fixture_shmem_roundtrip_and_versions() {
    let Some(fixture) = fixture_data_dir() else {
        eprintln!("skipping: fixture missing");
        return;
    };
    let bytes = std::fs::read(fixture.join("shmem")).unwrap();
    let shmem = Shmem::parse(&bytes).unwrap();
    assert_eq!(shmem.to_bytes(), bytes, "shmem roundtrip mismatch");

    // Each bucket's live version must name an existing idx file.
    let versions = shmem.versions();
    for (bucket, version) in versions.iter().enumerate() {
        let name = format!("{bucket:02x}{version:08x}.idx");
        assert!(
            fixture.join(&name).is_file(),
            "live idx {name} missing"
        );
    }
}

#[test]
fn fixture_read_blobs_and_ekey_md5() {
    let Some(fixture) = fixture_data_dir() else {
        eprintln!("skipping: fixture missing");
        return;
    };
    let storage = Storage::open(&fixture).unwrap();
    assert!(storage.entry_count() > 0);

    // Collect a handful of real entries whose blobs lie in data.000..002.
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(&fixture).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".idx") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).unwrap();
        let idx = IdxFile::parse(&bytes).unwrap();
        for e in idx.entries {
            if e.archive <= 2
                && e.size > 30
                && e.offset < 16 * 1024 * 1024
                && (e.offset as u64 + e.size as u64) <= 16 * 1024 * 1024
            {
                candidates.push(e);
            }
        }
    }
    assert!(!candidates.is_empty());

    let mut checked = 0;
    let mut header_rule = false;
    let mut whole_rule = false;
    for e in candidates.into_iter().take(6) {
        // Reconstruct the full key the way the local header stores it: 9-byte
        // prefix followed by 7 zero bytes.
        let mut ekey = [0u8; 16];
        ekey[0..9].copy_from_slice(&e.key);
        let blob = storage.read_blob(&ekey).unwrap();
        assert_eq!(&blob[0..4], b"BLTE");

        let header_size = u32::from_be_bytes([blob[4], blob[5], blob[6], blob[7]]) as usize;
        let digest = md5::Md5::digest(if header_size == 0 {
            whole_rule = true;
            &blob[..]
        } else {
            header_rule = true;
            &blob[..header_size]
        });
        // Only the 9-byte prefix is stored in the journal; compare that.
        assert_eq!(&digest.as_slice()[0..9], &e.key, "ekey md5 mismatch");
        checked += 1;
    }
    assert!(checked >= 3);
    // Report which md5 rule held.
    eprintln!(
        "ekey md5 rule: header_size!=0 -> first header_size bytes = {}; header_size==0 -> whole blob = {}",
        header_rule, whole_rule
    );
}

#[test]
fn fixture_update_commit_reopen() {
    let Some(fixture) = fixture_data_dir() else {
        eprintln!("skipping: fixture missing");
        return;
    };

    // Work on a private copy so the fixture stays read-only.
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixture, dir.path());

    let storage = Storage::open(dir.path()).unwrap();
    let before_versions = {
        let bytes = std::fs::read(dir.path().join("shmem")).unwrap();
        Shmem::parse(&bytes).unwrap().versions()
    };

    let mut rng = Rng(0xdead_beef_0000_0001);
    let mut blobs = Vec::new();
    for _ in 0..3 {
        let ekey = rng.ekey();
        let blob = rng.blob(128);
        blobs.push((ekey, blob));
    }
    let touched: BTreeSet<u8> = blobs
        .iter()
        .map(|(ekey, _)| bucket_of(&ekey[0..9].try_into().unwrap()))
        .collect();

    let mut up = storage.begin_update().unwrap();
    for (ekey, blob) in &blobs {
        up.append(ekey, blob).unwrap();
    }
    up.commit().unwrap();

    // Reopen and verify.
    let storage = Storage::open(dir.path()).unwrap();
    for (ekey, blob) in &blobs {
        let entry = storage.locate(ekey).unwrap();
        assert_eq!(&entry.key, &ekey[0..9]);
        assert_eq!(&storage.read_blob(ekey).unwrap(), blob);
    }

    // Only touched buckets got a version bump.
    let after_versions = {
        let bytes = std::fs::read(dir.path().join("shmem")).unwrap();
        Shmem::parse(&bytes).unwrap().versions()
    };
    for bucket in 0..16u8 {
        if touched.contains(&bucket) {
            assert_eq!(after_versions[bucket as usize], before_versions[bucket as usize] + 1);
            // Old live idx removed.
            let old = format!("{bucket:02x}{:08x}.idx", before_versions[bucket as usize]);
            assert!(!dir.path().join(&old).exists(), "superseded {old} not removed");
            // New live idx present.
            let new = format!("{bucket:02x}{:08x}.idx", after_versions[bucket as usize]);
            assert!(dir.path().join(&new).exists());
        } else {
            assert_eq!(after_versions[bucket as usize], before_versions[bucket as usize]);
        }
    }

    // A second update advances the touched buckets to version+2 and reopens.
    let storage = Storage::open(dir.path()).unwrap();
    let mut up = storage.begin_update().unwrap();
    // Pick an extra key that lands in a bucket already touched by the first
    // update, so we observe version+2 there.
    let extra = loop {
        let ekey = rng.ekey();
        let b = bucket_of(&ekey[0..9].try_into().unwrap());
        if touched.contains(&b) {
            break (ekey, rng.blob(32));
        }
    };
    up.append(&extra.0, &extra.1).unwrap();
    up.commit().unwrap();

    let storage = Storage::open(dir.path()).unwrap();
    assert_eq!(&storage.read_blob(&extra.0).unwrap(), &extra.1);
    let extra_bucket = bucket_of(&extra.0[0..9].try_into().unwrap()) as usize;
    assert_eq!(
        {
            let bytes = std::fs::read(dir.path().join("shmem")).unwrap();
            Shmem::parse(&bytes).unwrap().versions()[extra_bucket]
        },
        before_versions[extra_bucket] + 2
    );
}

/// A storage made from nothing opens, takes blobs in two separate commits and reads them back.
#[test]
fn created_storage_takes_blobs_across_commits() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("Data/data");
    Storage::create(&data, "c:/Program Files (x86)/Test Game/Data/data").unwrap();
    assert!(Storage::create(&data, "x").is_err(), "an existing storage is not overwritten");
    let shmem = std::fs::read(data.join("shmem")).unwrap();
    assert!(String::from_utf8_lossy(&shmem).contains("Global\\c:/Program Files (x86)/Test Game/Data/data"));

    let st = Storage::open(&data).unwrap();
    assert_eq!(st.entry_count(), 0);
    let mut all = vec![];
    for round in 0..2u8 {
        let st = Storage::open(&data).unwrap();
        let mut up = st.begin_update().unwrap();
        for i in 0..40u8 {
            let mut ekey = [0u8; 16];
            ekey[0] = i.wrapping_mul(37).wrapping_add(round);
            ekey[1] = round;
            ekey[2] = i;
            let blob = vec![i ^ round; 50 + usize::from(i)];
            up.append(&ekey, &blob).unwrap();
            all.push((ekey, blob));
        }
        up.commit().unwrap();
    }
    let st = Storage::open(&data).unwrap();
    assert_eq!(st.entry_count(), 80);
    for (ekey, blob) in &all {
        assert_eq!(&st.read_blob(ekey).unwrap(), blob);
    }
}
