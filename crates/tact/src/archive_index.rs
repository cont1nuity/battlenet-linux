//! CDN archive `.index` files (and archive-group / loose-file indexes).
//!
//! The file is a run of `block_size`-byte entry blocks, then a table-of-contents
//! (last key + block md5 per block), then a 28-byte footer whose layout fields
//! drive the entry size. Entries are stored sorted by ekey.

use crate::bytes::{be_n, le32};
use crate::{md5_digest, Error, Key};

/// One index record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub ekey: Key,
    pub size: u32,
    pub offset: u32,
    /// Archive index, populated only for group indexes.
    pub archive: Option<u16>,
}

/// A parsed archive index.
pub struct ArchiveIndex {
    pub entries: Vec<IndexEntry>,
    pub is_group: bool,
    pub block_size: u32,
    pub num_elements: u32,
    pub key_bytes: u8,
    pub size_bytes: u8,
    pub offset_bytes: u8,
    pub hash_bytes: u8,
}

impl ArchiveIndex {
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        if data.len() < 28 {
            return Err(Error::Truncated);
        }
        let footer = &data[data.len() - 28..];
        let hash_bytes = footer[15] as usize;
        if hash_bytes != 8 {
            return Err(Error::UnsupportedHashSize(footer[15]));
        }
        let key_bytes = footer[14] as usize;
        let size_bytes = footer[13] as usize;
        let offset_bytes = footer[12] as usize;
        let block_size = (footer[11] as usize) << 10;
        let num_elements = le32(footer, 16);
        let toc_hash = &footer[0..hash_bytes];
        let footer_hash = &footer[20..20 + hash_bytes];

        // Footer hash covers the footer after toc_hash with footer_hash zeroed.
        let mut fh_input = footer[8..20].to_vec();
        fh_input.extend_from_slice(&[0u8; 8]);
        if md5_digest(&fh_input)[..hash_bytes] != *footer_hash {
            return Err(Error::FooterHashMismatch);
        }

        let toc_entry_size = key_bytes + hash_bytes;
        let rem = data.len() - 28;
        let span = block_size + toc_entry_size;
        if span == 0 || !rem.is_multiple_of(span) {
            return Err(Error::Truncated);
        }
        let num_blocks = rem / span;
        let toc_start = num_blocks * block_size;
        let toc = &data[toc_start..toc_start + num_blocks * toc_entry_size];

        // toc hash covers the whole toc.
        if md5_digest(toc)[..hash_bytes] != *toc_hash {
            return Err(Error::FooterHashMismatch);
        }

        let entry_size = key_bytes + size_bytes + offset_bytes;
        if entry_size == 0 {
            return Err(Error::UnsupportedOffsetSize(offset_bytes as u8));
        }
        let is_group = offset_bytes != 0 && offset_bytes != 4;
        let mut entries = Vec::new();
        for b in 0..num_blocks {
            let block = &data[b * block_size..(b + 1) * block_size];
            let block_hash = &toc[num_blocks * key_bytes + b * hash_bytes
                ..num_blocks * key_bytes + (b + 1) * hash_bytes];
            if md5_digest(block)[..hash_bytes] != *block_hash {
                return Err(Error::BlockHashMismatch(b));
            }
            let mut j = 0;
            while j + entry_size <= block_size {
                let rec = &block[j..j + entry_size];
                let mut ekey = [0u8; 16];
                ekey.copy_from_slice(&rec[..key_bytes]);
                if ekey == [0u8; 16] {
                    break; // zero padding
                }
                let size = u32::try_from(be_n(rec, key_bytes, size_bytes))
                    .map_err(|_| Error::Overflow)?;
                let (offset, archive) = match offset_bytes {
                    0 => (0u32, None),
                    4 => (be_n(rec, key_bytes + size_bytes, 4) as u32, None),
                    5 | 6 => {
                        let arch_bytes = offset_bytes - 4;
                        let archive = be_n(rec, key_bytes + size_bytes, arch_bytes) as u16;
                        let offset = be_n(rec, key_bytes + size_bytes + arch_bytes, 4) as u32;
                        (offset, Some(archive))
                    }
                    n => return Err(Error::UnsupportedOffsetSize(n as u8)),
                };
                entries.push(IndexEntry {
                    ekey,
                    size,
                    offset,
                    archive,
                });
                j += entry_size;
            }
        }

        Ok(ArchiveIndex {
            entries,
            is_group,
            block_size: block_size as u32,
            num_elements,
            key_bytes: key_bytes as u8,
            size_bytes: size_bytes as u8,
            offset_bytes: offset_bytes as u8,
            hash_bytes: hash_bytes as u8,
        })
    }

    /// Binary search for an entry by its encoding key.
    pub fn lookup(&self, ekey: &Key) -> Option<&IndexEntry> {
        self.entries
            .binary_search_by(|e| e.ekey.cmp(ekey))
            .ok()
            .map(|i| &self.entries[i])
    }
}
