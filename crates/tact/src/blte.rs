//! BLTE (block-table encoding) container decode.
//!
//! Layout: `"BLTE"` magic, then a big-endian `header_size`. A `header_size` of
//! 0 means a single chunk with no frame table (the mode byte follows the 8-byte
//! header); otherwise the header holds a frame table (table-format byte 0x0F,
//! a u24 block count, then per-block `raw_size`/`logical_size`/md5) and the
//! value of `header_size` is the total header length.

use std::io::Read;

use crate::bytes::be32;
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

/// Decode a BLTE blob, verifying per-chunk md5 when a frame table is present.
pub fn decode(blob: &[u8]) -> Result<Vec<u8>, Error> {
    let (data_off, chunks) = read_header(blob)?;
    let mut out = Vec::new();
    match chunks {
        None => {
            if blob.len() <= data_off {
                return Err(Error::Truncated);
            }
            decode_chunk(blob[data_off], &blob[data_off + 1..], &mut out)?;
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
                decode_chunk(chunk[0], &chunk[1..], &mut out)?;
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

fn decode_chunk(mode: u8, payload: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
    match mode {
        b'N' => out.extend_from_slice(payload),
        b'Z' => {
            flate2::read::ZlibDecoder::new(payload)
                .read_to_end(out)
                .map_err(|_| Error::Zlib)?;
        }
        b'E' | b'4' | b'F' => return Err(Error::Unsupported { mode }),
        other => return Err(Error::Unsupported { mode: other }),
    }
    Ok(())
}
