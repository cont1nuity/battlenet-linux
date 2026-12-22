//! BLTE (block-table encoding) container decode.
//!
//! Layout: `"BLTE"` magic, then a big-endian `header_size`. A `header_size` of
//! 0 means a single chunk with no frame table (the mode byte follows the 8-byte
//! header); otherwise the header holds a frame table (table-format byte 0x0F,
//! a u24 block count, then per-block `raw_size`/`logical_size`/md5) and the
//! value of `header_size` is the total header length.

use std::collections::HashMap;
use std::io::Read;

use crate::bytes::{be32, le32};
use crate::{md5_digest, Error, Key};

struct Chunk {
    raw_size: usize,
    logical_size: usize,
    hash: [u8; 16],
}

/// Parse the header, returning the data offset and, if chunked, the block table.
fn read_header(blob: &[u8]) -> Result<(usize, Option<Vec<Chunk>>), Error> {
    if blob.len() < 8 {
        return Err(Error::Truncated);
    }
    if &blob[..4] != b"BLTE" {
        return Err(Error::InvalidMagic { expected: "BLTE" });
    }
    let hs = be32(blob, 4) as usize;
    if hs == 0 {
        // Single chunk, no frame table.
        return Ok((8, None));
    }
    if hs < 12 || blob.len() < hs {
        return Err(Error::Truncated);
    }
    if blob[8] != 0x0F {
        return Err(Error::TableFormat(blob[8]));
    }
    let num_blocks = ((blob[9] as usize) << 16) | ((blob[10] as usize) << 8) | (blob[11] as usize);
    if num_blocks == 0 {
        return Err(Error::Truncated);
    }
    if hs != 12 + num_blocks * 24 {
        return Err(Error::Truncated);
    }
    let mut chunks = Vec::with_capacity(num_blocks);
    let mut off = 12;
    for _ in 0..num_blocks {
        let raw_size = be32(blob, off) as usize;
        let logical_size = be32(blob, off + 4) as usize;
        let mut hash = [0u8; 16];
        hash.copy_from_slice(&blob[off + 8..off + 24]);
        chunks.push(Chunk {
            raw_size,
            logical_size,
            hash,
        });
        off += 24;
    }
    Ok((hs, Some(chunks)))
}

/// Keys of encrypted chunks by their name.
pub type KeyRing = HashMap<u64, Key>;

/// Reads the key ring Blizzard publishes next to a build: lines of `key-<name> = <key>`.
pub fn parse_key_ring(text: &str) -> KeyRing {
    let entry = |line: &str| {
        let (name, key) = line.trim().strip_prefix("key-")?.split_once('=')?;
        Some((u64::from_str_radix(name.trim(), 16).ok()?, crate::parse_hex_key(key.trim()).ok()?))
    };
    text.lines().filter_map(entry).collect()
}

/// [`decode_with`] for a blob without encrypted chunks.
pub fn decode(blob: &[u8]) -> Result<Vec<u8>, Error> {
    decode_with(blob, &KeyRing::new())
}

/// Decode a BLTE blob, verifying per-chunk md5 when a frame table is present.
pub fn decode_with(blob: &[u8], keys: &KeyRing) -> Result<Vec<u8>, Error> {
    let (data_off, chunks) = read_header(blob)?;
    let mut out = Vec::new();
    match chunks {
        None => {
            if blob.len() <= data_off {
                return Err(Error::Truncated);
            }
            decode_chunk(&blob[data_off..], 0, keys, &mut out)?;
        }
        Some(chunks) => {
            let mut off = data_off;
            for (i, c) in chunks.iter().enumerate() {
                if c.raw_size == 0 {
                    return Err(Error::ChunkSize {
                        index: i,
                        got: 0,
                        expected: c.logical_size,
                    });
                }
                let end = off + c.raw_size;
                if end > blob.len() {
                    return Err(Error::Truncated);
                }
                let chunk = &blob[off..end];
                if md5_digest(chunk) != c.hash {
                    return Err(Error::ChunkChecksum { index: i });
                }
                let before = out.len();
                decode_chunk(chunk, i, keys, &mut out)?;
                let got = out.len() - before;
                if got != c.logical_size {
                    return Err(Error::ChunkSize {
                        index: i,
                        got,
                        expected: c.logical_size,
                    });
                }
                off = end;
            }
        }
    }
    Ok(out)
}

/// Number of leading header bytes (magic + size field + frame table if any).
pub fn header_len(blob: &[u8]) -> Result<usize, Error> {
    read_header(blob).map(|(off, _)| off)
}

/// Check that `ekey` is the md5 of the BLTE header (or the whole blob for a
/// chunkless single-chunk file, whose `header_size` is 0).
pub fn verify_ekey(blob: &[u8], ekey: &Key) -> Result<(), Error> {
    if blob.len() < 8 {
        return Err(Error::Truncated);
    }
    if &blob[..4] != b"BLTE" {
        return Err(Error::InvalidMagic { expected: "BLTE" });
    }
    let hs = be32(blob, 4) as usize;
    let digest = if hs == 0 {
        // Chunkless BLTE hashes the entire encoded file.
        md5_digest(blob)
    } else {
        if blob.len() < hs {
            return Err(Error::Truncated);
        }
        md5_digest(&blob[..hs])
    };
    if digest != *ekey {
        return Err(Error::EkeyMismatch);
    }
    Ok(())
}

/// Encode raw data as a chunkless BLTE blob with one `N` (plain) chunk.
pub fn encode_single_chunk_raw(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + data.len());
    out.extend_from_slice(b"BLTE");
    out.extend_from_slice(&[0, 0, 0, 0]); // header_size == 0
    out.push(b'N');
    out.extend_from_slice(data);
    out
}

fn decode_chunk(chunk: &[u8], index: usize, keys: &KeyRing, out: &mut Vec<u8>) -> Result<(), Error> {
    let (&mode, payload) = chunk.split_first().ok_or(Error::Truncated)?;
    match mode {
        b'N' => out.extend_from_slice(payload),
        b'Z' => {
            flate2::read::ZlibDecoder::new(payload)
                .read_to_end(out)
                .map_err(|_| Error::Zlib)?;
        }
        b'E' => {
            let inner = decrypt(payload, index, keys)?;
            // What is inside is a chunk again, but never another encrypted one.
            if inner.first() == Some(&b'E') {
                return Err(Error::Unsupported { mode });
            }
            decode_chunk(&inner, index, keys, out)?;
        }
        b'4' | b'F' => return Err(Error::Unsupported { mode }),
        other => return Err(Error::Unsupported { mode: other }),
    }
    Ok(())
}

/// Payload of an `E` chunk: name length (8), key name, IV length, IV, cipher (`S` for Salsa20), encrypted chunk.
fn decrypt(payload: &[u8], index: usize, keys: &KeyRing) -> Result<Vec<u8>, Error> {
    let (&name_len, rest) = payload.split_first().ok_or(Error::Truncated)?;
    let (name, rest) = rest.split_at_checked(name_len as usize).ok_or(Error::Truncated)?;
    // The ring spells the name in the order of these bytes.
    let name = u64::from_be_bytes(name.try_into().map_err(|_| Error::Unsupported { mode: b'E' })?);
    let (&iv_len, rest) = rest.split_first().ok_or(Error::Truncated)?;
    let (iv, rest) = rest.split_at_checked(iv_len as usize).ok_or(Error::Truncated)?;
    let (&cipher, data) = rest.split_first().ok_or(Error::Truncated)?;
    if cipher != b'S' || iv.len() > 8 {
        return Err(Error::Unsupported { mode: cipher });
    }
    let key = keys.get(&name).ok_or(Error::Encrypted(name))?;
    let mut nonce = [0u8; 8];
    nonce[..iv.len()].copy_from_slice(iv);
    // Every chunk of a file has the same IV; its number makes the difference.
    for (n, i) in nonce.iter_mut().zip((index as u32).to_le_bytes()) {
        *n ^= i;
    }
    let mut out = data.to_vec();
    salsa20(key, &nonce, &mut out);
    Ok(out)
}

/// Salsa20 with a 128-bit key, which the `salsa20` crate does not offer.
fn salsa20(key: &Key, nonce: &[u8; 8], data: &mut [u8]) {
    let k = |i: usize| le32(key, i * 4);
    let c = |i: usize| le32(b"expand 16-byte k", i * 4);
    for (block, chunk) in data.chunks_mut(64).enumerate() {
        let n = block as u64;
        #[rustfmt::skip]
        let start = [
            c(0), k(0), k(1), k(2),
            k(3), c(1), le32(nonce, 0), le32(nonce, 4),
            n as u32, (n >> 32) as u32, c(2), k(0),
            k(1), k(2), k(3), c(3),
        ];
        let mut x = start;
        for _ in 0..10 {
            for [a, b, c, d] in [[0, 4, 8, 12], [5, 9, 13, 1], [10, 14, 2, 6], [15, 3, 7, 11], [0, 1, 2, 3], [5, 6, 7, 4], [10, 11, 8, 9], [15, 12, 13, 14]] {
                x[b] ^= x[a].wrapping_add(x[d]).rotate_left(7);
                x[c] ^= x[b].wrapping_add(x[a]).rotate_left(9);
                x[d] ^= x[c].wrapping_add(x[b]).rotate_left(13);
                x[a] ^= x[d].wrapping_add(x[c]).rotate_left(18);
            }
        }
        let stream = x.iter().zip(start).flat_map(|(x, s)| x.wrapping_add(s).to_le_bytes());
        for (d, s) in chunk.iter_mut().zip(stream) {
            *d ^= s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salsa20_matches_the_published_vector() {
        // ECRYPT, 128-bit key, set 1, vector 0
        let mut key = [0u8; 16];
        key[0] = 0x80;
        let mut data = [0u8; 64];
        salsa20(&key, &[0; 8], &mut data);
        let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(hex, "4DFA5E481DA23EA09A31022050859936DA52FCEE218005164F267CB65F5CFD7F2B4F97E0FF16924A52DF269515110A07F9E460BC65EF95DA58F740B7D1DBB0AA");
    }

    #[test]
    fn encrypted_chunks_open_with_the_key_of_the_ring() {
        let keys = parse_key_ring("# a comment\nkey-671AC7881E084970 = 000102030405060708090a0b0c0d0e0f\nkey-bad = 1\n");
        assert_eq!(keys.len(), 1);
        let key = keys[&0x671AC7881E084970];
        let mut table = vec![];
        let mut body = vec![];
        for (i, text) in ["first ", "second"].iter().enumerate() {
            let mut inner = format!("N{text}").into_bytes();
            salsa20(&key, &[1 ^ i as u8, 2, 3, 4, 0, 0, 0, 0], &mut inner);
            let mut chunk = b"E\x08\x67\x1A\xC7\x88\x1E\x08\x49\x70\x04\x01\x02\x03\x04S".to_vec();
            chunk.extend(inner);
            table.extend((chunk.len() as u32).to_be_bytes());
            table.extend((text.len() as u32).to_be_bytes());
            table.extend(md5_digest(&chunk));
            body.extend(chunk);
        }
        let mut blob = b"BLTE\0\0\0\x3C\x0F\0\0\x02".to_vec();
        blob.extend(table);
        blob.extend(body);
        assert_eq!(decode_with(&blob, &keys).unwrap(), b"first second");
        assert!(matches!(decode(&blob), Err(Error::Encrypted(0x671AC7881E084970))));
        for len in 0..blob.len() {
            assert!(decode_with(&blob[..len], &keys).is_err());
        }
    }
}
