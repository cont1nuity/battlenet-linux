//! Synthetic BLTE tests (no fixtures).

use bnet_tact::blte::{decode, encode_single_chunk_raw, header_len};
use bnet_tact::Error;
use md5::Digest;

fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn chunkless(mode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"BLTE");
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.push(mode);
    out.extend_from_slice(payload);
    out
}

/// Build a chunked BLTE blob. `chunks` is `(mode, payload, logical_size)`.
fn chunked(chunks: &[(u8, &[u8], usize)]) -> Vec<u8> {
    let n = chunks.len();
    let header_size = 12 + 24 * n;
    let mut out = Vec::new();
    out.extend_from_slice(b"BLTE");
    out.extend_from_slice(&(header_size as u32).to_be_bytes());
    out.push(0x0F);
    out.extend_from_slice(&(n as u32).to_be_bytes()[1..4]); // u24 count
    let mut body = Vec::new();
    for (mode, payload, logical) in chunks {
        let mut raw = Vec::with_capacity(1 + payload.len());
        raw.push(*mode);
        raw.extend_from_slice(payload);
        out.extend_from_slice(&(raw.len() as u32).to_be_bytes());
        out.extend_from_slice(&(*logical as u32).to_be_bytes());
        out.extend_from_slice(&md5::Md5::digest(&raw));
        body.extend_from_slice(&raw);
    }
    out.extend_from_slice(&body);
    out
}

#[test]
fn raw_single_chunk_roundtrip() {
    let data = b"hello world";
    let blob = encode_single_chunk_raw(data);
    assert_eq!(blob[..8], *b"BLTE\0\0\0\0");
    assert_eq!(blob[8], b'N');
    assert_eq!(decode(&blob).unwrap(), data);
    assert_eq!(header_len(&blob).unwrap(), 8);
}

#[test]
fn zlib_single_chunk() {
    let data = b"the quick brown fox jumps over the lazy dog";
    let blob = chunkless(b'Z', &zlib(data));
    assert_eq!(decode(&blob).unwrap(), data);
}

#[test]
fn multi_chunk_n_and_z() {
    let a = b"first raw chunk";
    let b = b"second zlib chunk ".repeat(8);
    let blob = chunked(&[
        (b'N', a, a.len()),
        (b'Z', &zlib(&b), b.len()),
        (b'N', b"tail", 4),
    ]);
    let mut expect = a.to_vec();
    expect.extend_from_slice(&b);
    expect.extend_from_slice(b"tail");
    assert_eq!(decode(&blob).unwrap(), expect);
}

#[test]
fn bad_chunk_md5_is_rejected() {
    let a = b"payload";
    let mut blob = chunked(&[(b'N', a, a.len()), (b'N', b"second", 6)]);
    // Corrupt the first block's stored checksum (at offset 12+8).
    blob[12 + 8] ^= 0xff;
    match decode(&blob) {
        Err(Error::ChunkChecksum { index: 0 }) => {}
        other => panic!("expected ChunkChecksum, got {other:?}"),
    }
}

#[test]
fn chunk_size_mismatch_is_rejected() {
    let blob = chunked(&[(b'N', b"abc", 999)]);
    match decode(&blob) {
        Err(Error::ChunkSize { index: 0, .. }) => {}
        other => panic!("expected ChunkSize, got {other:?}"),
    }
}

#[test]
fn unsupported_modes() {
    for &mode in b"E4F" {
        let blob = chunkless(mode, b"whatever");
        match decode(&blob) {
            Err(Error::Unsupported { mode: m }) => assert_eq!(m, mode),
            other => panic!("expected Unsupported for {mode}, got {other:?}"),
        }
    }
}

#[test]
fn truncated_input_never_panics() {
    let blob = encode_single_chunk_raw(b"data");
    for len in 0..blob.len() {
        let _ = decode(&blob[..len]); // chunkless "N" with empty payload is valid at len 9
    }
    assert!(decode(&[]).is_err());
    assert!(decode(b"BLTE").is_err());
    assert!(decode(b"not-blte!").is_err());
}
