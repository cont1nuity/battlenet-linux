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
