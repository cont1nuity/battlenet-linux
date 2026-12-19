//! INSTALL manifest ("IN" magic), version 1. Input is BLTE-decoded.

use crate::bytes::{be16, be32};
use crate::download::{bit_is_set, read_cstring, Tag};
use crate::{Error, Key};

/// One install entry (a file to place on disk).
#[derive(Debug, Clone)]
pub struct InstallEntry {
    pub name: String,
    pub ckey: Key,
    pub size: u64,
    // Entry index, used by `entry_has_tag` to look up the per-tag masks.
    index: usize,
}

/// A parsed install manifest.
#[derive(Debug, Clone)]
pub struct InstallManifest {
    pub entries: Vec<InstallEntry>,
    pub tags: Vec<Tag>,
    // Per-tag bitmasks (parallel to `tags`); bit i (MSB-first) set if entry i is tagged.
    tag_masks: Vec<Vec<u8>>,
}

impl InstallManifest {
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        if data.len() < 10 {
            return Err(Error::Truncated);
        }
        if &data[..2] != b"IN" {
            return Err(Error::InvalidMagic { expected: "IN" });
        }
        if data[2] != 1 {
            return Err(Error::UnsupportedVersion {
                what: "install",
                version: data[2],
            });
        }
        let hash_size = data[3] as usize;
        let tag_count = be16(data, 4) as usize;
        let entry_count = be32(data, 6) as usize;
        let mut off = 10;

        let mask_len = entry_count.div_ceil(8);
        let mut tags = Vec::with_capacity(tag_count);
        let mut tag_masks = Vec::with_capacity(tag_count);
        for _ in 0..tag_count {
            let name = read_cstring(data, &mut off)?;
            if off + 2 > data.len() {
                return Err(Error::Truncated);
            }
            let kind = be16(data, off);
            off += 2;
            if off + mask_len > data.len() {
                return Err(Error::Truncated);
            }
            let mask = data[off..off + mask_len].to_vec();
            off += mask_len;
            tags.push(Tag { name, kind });
            tag_masks.push(mask);
        }

        let mut entries = Vec::with_capacity(entry_count);
        for i in 0..entry_count {
            let name = read_cstring(data, &mut off)?;
            if off + hash_size > data.len() {
                return Err(Error::Truncated);
            }
            let mut ckey = [0u8; 16];
            ckey.copy_from_slice(&data[off..off + hash_size]);
            off += hash_size;
            if off + 4 > data.len() {
                return Err(Error::Truncated);
            }
            let size = be32(data, off) as u64;
            off += 4;
            entries.push(InstallEntry {
                name,
                ckey,
                size,
                index: i,
            });
        }

        Ok(InstallManifest {
            entries,
            tags,
            tag_masks,
        })
    }

    /// Whether `e` belongs to the named tag.
    pub fn entry_has_tag(&self, e: &InstallEntry, tag: &str) -> bool {
        let Some(i) = self.tags.iter().position(|t| t.name == tag) else {
            return false;
        };
        bit_is_set(&self.tag_masks[i], e.index)
    }
}
