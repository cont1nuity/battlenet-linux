//! End-to-end tests against the real `fixtures/agent` CDN files.

use std::path::Path;

use bnet_tact::archive_index::ArchiveIndex;
use bnet_tact::blte::{decode, header_len, verify_ekey};
use bnet_tact::config::{BuildConfig, CdnConfig};
use bnet_tact::download::DownloadManifest;
use bnet_tact::encoding::EncodingFile;
use bnet_tact::install::InstallManifest;
use bnet_tact::{hex_key, parse_hex_key, Key};
use md5::Digest;

/// The binary CDN files are not part of the public repository (they are Blizzard's data); without them these tests skip.
fn missing_binary_fixtures() -> bool {
    let absent = !Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/agent/archive1.data.head").is_file();
    if absent {
        eprintln!("skipped: fixtures/agent has no binary CDN files");
    }
    absent
}

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/agent")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn md5_hex(data: &[u8]) -> String {
    let h: [u8; 16] = md5::Md5::digest(data).into();
    hex_key(&h)
}

fn key(s: &str) -> Key {
    parse_hex_key(s).unwrap()
}

const ARCHIVE_SIZE: u64 = 142_550_303;

#[test]
fn decode_all_four_blte_fixtures() {
    if missing_binary_fixtures() {
        return;
    }
    let cases = [
        ("encoding.blte", "EN", "2b7e32b42c6622610eb07e89964ab2b5"),
        ("install.blte", "IN", "d163fcde6544e44d5d4e3e5e4e5c82d3"),
        ("download.blte", "DL", "26a6e31f5ad7330f416e68aa2b9f3e1f"),
        // The fixture's size file is a Download Size manifest, magic "DS".
        ("size.blte", "DS", "9b7ed0189950839e14defd51b3cda66e"),
    ];
    for (file, magic, ckey) in cases {
        let blob = fixture(file);
        let decoded = decode(&blob).unwrap();
        assert_eq!(&decoded[..2], magic.as_bytes(), "{file} magic");
        assert_eq!(md5_hex(&decoded), ckey, "{file} ckey");
    }
}

#[test]
fn verify_ekey_for_all_four_fixtures() {
    if missing_binary_fixtures() {
        return;
    }
    let cases = [
        ("encoding.blte", "afd92f011ea5e60fcb94e63655ef9fee", 180),
        ("install.blte", "8fce9e0d98a24472fb8cdb33620e5241", 60),
        ("download.blte", "9385cf0841e85297cca8ec20c3593a8f", 84),
        ("size.blte", "2b81f043d0ffe9df373cc391678158cc", 84),
    ];
    for (file, ekey, hl) in cases {
        let blob = fixture(file);
        assert_eq!(header_len(&blob).unwrap(), hl, "{file} header_len");
        verify_ekey(&blob, &key(ekey)).unwrap();
        // A wrong key must not verify.
        assert!(verify_ekey(&blob, &[0u8; 16]).is_err());
    }
}

#[test]
fn build_config_parses() {
    let bc = BuildConfig::parse(&String::from_utf8(fixture("buildconfig.txt")).unwrap()).unwrap();
    assert_eq!(hex_key(&bc.root), "73bfabf23b537bd2bbe37a47a6e3ce9a");
    assert_eq!(hex_key(&bc.install.0), "d163fcde6544e44d5d4e3e5e4e5c82d3");
    assert_eq!(hex_key(&bc.install.1.unwrap()), "8fce9e0d98a24472fb8cdb33620e5241");
    assert_eq!(hex_key(&bc.download.0), "26a6e31f5ad7330f416e68aa2b9f3e1f");
    assert_eq!(hex_key(&bc.download.1.unwrap()), "9385cf0841e85297cca8ec20c3593a8f");
    let size = bc.size.unwrap();
    assert_eq!(hex_key(&size.0), "9b7ed0189950839e14defd51b3cda66e");
    assert_eq!(hex_key(&size.1.unwrap()), "2b81f043d0ffe9df373cc391678158cc");
    assert_eq!(hex_key(&bc.encoding.0), "2b7e32b42c6622610eb07e89964ab2b5");
    assert_eq!(hex_key(&bc.encoding.1), "afd92f011ea5e60fcb94e63655ef9fee");
    assert_eq!(bc.build_uid.as_deref(), Some("agent"));
    assert_eq!(bc.build_name.as_deref(), Some("9922_release_2.42.2"));
    assert_eq!(bc.install_sizes, vec![4050, 4113]);
}

#[test]
fn cdn_config_parses() {
    let cc = CdnConfig::parse(&String::from_utf8(fixture("cdnconfig.txt")).unwrap()).unwrap();
    assert_eq!(cc.archives.len(), 3);
    assert_eq!(
        hex_key(&cc.archives[0]),
        "1f852b1d2b58b5d5c2fa2c9b42523791"
    );
    assert_eq!(
        hex_key(&cc.archive_group.unwrap()),
        "ff20b3030a84b3d9d8fcbc28192df92e"
    );
    assert_eq!(cc.archives_index_size, vec![8268, 12388, 12388]);
    assert_eq!(cc.patch_archives.len(), 9);
    assert_eq!(
        hex_key(&cc.patch_archive_group.unwrap()),
        "76bdf9f7500c8c5e75dc7fa2f73a1529"
    );
    assert_eq!(
        hex_key(&cc.file_index.unwrap()),
        "bb585062d6ddd896300e28a0e490431e"
    );
}

#[test]
fn encoding_resolves_keys() {
    if missing_binary_fixtures() {
        return;
    }
    let enc = EncodingFile::parse(&decode(&fixture("encoding.blte")).unwrap()).unwrap();
    assert_eq!(enc.ckey_count(), 43);

    let root = key("73bfabf23b537bd2bbe37a47a6e3ce9a");
    let (size, ekeys) = enc.ekeys_for_ckey(&root).expect("root resolves");
    assert!(size > 0);
    assert!(!ekeys.is_empty());

    let install = key("d163fcde6544e44d5d4e3e5e4e5c82d3");
    assert!(enc.ekeys_for_ckey(&install).is_some());

    let download = key("26a6e31f5ad7330f416e68aa2b9f3e1f");
    assert!(enc.ekeys_for_ckey(&download).is_some());

    // The size file's ekey maps to a block espec and its encoded size.
    let size_ekey = key("2b81f043d0ffe9df373cc391678158cc");
    let (espec, encoded_size) = enc.ekey_info(&size_ekey).expect("size ekey info");
    assert_eq!(espec, "b:{15=n,42=z,64K*=n}");
    assert_eq!(encoded_size, 658);

    // Unknown keys resolve to nothing.
    assert!(enc.ekeys_for_ckey(&[0u8; 16]).is_none());
    assert!(enc.ekey_info(&[0u8; 16]).is_none());
}

#[test]
fn archive_index_parses_and_looks_up() {
    if missing_binary_fixtures() {
        return;
    }
    let idx = ArchiveIndex::parse(&fixture("archive1.index")).unwrap();
    assert!(!idx.is_group);
    assert_eq!(idx.entries.len(), 456);
    assert!(!idx.entries.is_empty());
    assert_eq!(idx.num_elements, 456);

    // Sorted by ekey, so binary search finds every entry.
    for e in &idx.entries {
        let found = idx.lookup(&e.ekey).unwrap();
        assert_eq!(found, e);
    }
    assert!(idx.lookup(&[0u8; 16]).is_none());

    // Offsets + sizes lie within the archive.
    for e in &idx.entries {
        assert!((e.offset as u64) + (e.size as u64) <= ARCHIVE_SIZE);
    }
}

#[test]
fn archive_head_entries_verify_ekey() {
    if missing_binary_fixtures() {
        return;
    }
    let idx = ArchiveIndex::parse(&fixture("archive1.index")).unwrap();
    let head = fixture("archive1.data.head");
    let mut checked = 0;
    for e in &idx.entries {
        let start = e.offset as usize;
        let end = start + e.size as usize;
        if end <= head.len() {
            verify_ekey(&head[start..end], &e.ekey).expect("blob ekey matches");
            checked += 1;
        }
    }
    assert!(checked > 0, "some entries should fit within the 1 MiB head");
}

#[test]
fn file_index_parses() {
    if missing_binary_fixtures() {
        return;
    }
    let idx = ArchiveIndex::parse(&fixture("file-index.index")).unwrap();
    // Loose-file index: no offset field, no archive.
    assert!(!idx.is_group);
    assert_eq!(idx.offset_bytes, 0);
    assert_eq!(idx.entries.len(), 829);
    for e in &idx.entries {
        assert_eq!(e.offset, 0);
        assert_eq!(e.archive, None);
        assert!(idx.lookup(&e.ekey).is_some());
    }
}

#[test]
fn download_manifest_parses() {
    if missing_binary_fixtures() {
        return;
    }
    let dl = DownloadManifest::parse(&decode(&fixture("download.blte")).unwrap()).unwrap();
    assert_eq!(dl.entries.len(), 39);
    assert_eq!(dl.tags.len(), 3);

    let names: Vec<&str> = dl.tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["OSX", "Windows", "Volatile"]);
    assert_eq!(dl.tags[2].kind, 16384);

    assert_eq!(
        hex_key(&dl.entries[0].ekey),
        "e5e94675207cdd954db4ebc646e008ea"
    );
    assert_eq!(dl.entries[0].size, 41);
    assert_eq!(dl.entries[0].priority, 0);

    // Tag membership counts match the per-tag masks.
    let count = |tag: &str| dl.entries.iter().filter(|e| dl.entry_has_tag(e, tag)).count();
    assert_eq!(count("OSX"), 33);
    assert_eq!(count("Windows"), 7);
    assert_eq!(count("Volatile"), 3);
    assert_eq!(count("nonexistent"), 0);
}

#[test]
fn install_manifest_parses() {
    if missing_binary_fixtures() {
        return;
    }
    let ins = InstallManifest::parse(&decode(&fixture("install.blte")).unwrap()).unwrap();
    assert_eq!(ins.entries.len(), 55);
    assert_eq!(ins.tags.len(), 3);

    let names: Vec<&str> = ins.tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["OSX", "Windows", "Volatile"]);
    assert_eq!(ins.tags[2].kind, 16384);

    assert_eq!(
        ins.entries[0].name,
        "Agent.app/Contents/_CodeSignature/CodeResources"
    );
    assert_eq!(hex_key(&ins.entries[0].ckey), "54e2369fac94bb99ef2c93776598d766");
    assert_eq!(ins.entries[0].size, 2440);

    let count = |tag: &str| ins.entries.iter().filter(|e| ins.entry_has_tag(e, tag)).count();
    assert_eq!(count("OSX"), 49);
    assert_eq!(count("Windows"), 6);
    assert_eq!(count("Volatile"), 6);
}

#[test]
fn truncated_inputs_never_panic() {
    if missing_binary_fixtures() {
        return;
    }
    // Truncate each fixture at every length; parsing must return Err, never panic.
    let bltes = [
        fixture("encoding.blte"),
        fixture("install.blte"),
        fixture("download.blte"),
        fixture("size.blte"),
    ];
    for blob in &bltes {
        for len in 0..blob.len() {
            let _ = decode(&blob[..len]);
            let _ = header_len(&blob[..len]);
            let _ = verify_ekey(&blob[..len], &[0u8; 16]);
        }
    }

    for name in ["archive1.index", "file-index.index"] {
        let data = fixture(name);
        for len in 0..data.len() {
            let _ = ArchiveIndex::parse(&data[..len]);
        }
    }

    for name in ["encoding.blte", "install.blte", "download.blte"] {
        let decoded = decode(&fixture(name)).unwrap();
        for len in 0..decoded.len() {
            let _ = EncodingFile::parse(&decoded[..len]);
            let _ = DownloadManifest::parse(&decoded[..len]);
            let _ = InstallManifest::parse(&decoded[..len]);
        }
    }
}
