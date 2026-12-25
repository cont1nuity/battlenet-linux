//! DOWNLOAD manifest ("DL" magic), versions 1..=3. Input is BLTE-decoded.
//!
//! Tags carry a per-tag bitmask over entries; entries store only their index
//! and `entry_has_tag` consults the manifest's per-tag masks by that index.

use crate::bytes::{be16, be32, be40};
use crate::{Error, Key};

/// A manifest tag (name plus a game-specific type/kind).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub kind: u16,
}

/// One download entry.
#[derive(Debug, Clone)]
pub struct DownloadEntry {
    pub ekey: Key,
    pub size: u64,
    pub priority: i8,
    // Entry index, used by `entry_has_tag` to look up the per-tag masks.
    index: usize,
}

/// A parsed download manifest.
#[derive(Debug, Clone)]
pub struct DownloadManifest {
    pub entries: Vec<DownloadEntry>,
    pub tags: Vec<Tag>,
    // Per-tag bitmasks (parallel to `tags`); bit i (MSB-first) set if entry i is tagged.
    tag_masks: Vec<Vec<u8>>,
}

impl DownloadManifest {
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        if data.len() < 11 {
            return Err(Error::Truncated);
        }
        if &data[..2] != b"DL" {
            return Err(Error::InvalidMagic { expected: "DL" });
        }
        let version = data[2];
        if !(1..=3).contains(&version) {
            return Err(Error::UnsupportedVersion {
                what: "download",
                version,
            });
        }
        let hash_size = data[3] as usize;
        let has_checksum = data[4] != 0;
        let entry_count = be32(data, 5) as usize;
        let tag_count = be16(data, 9) as usize;
        let mut off = 11;
        let mut flag_bytes = 0usize;
        let mut base_priority = 0i8;
        if version >= 2 {
            if off >= data.len() {
                return Err(Error::Truncated);
            }
            flag_bytes = data[off] as usize;
            off += 1;
        }
        if version >= 3 {
            if off + 4 > data.len() {
                return Err(Error::Truncated);
            }
            base_priority = data[off] as i8;
            off += 4; // base_priority + 3 unknown bytes
        }

        let mut entries = Vec::with_capacity(entry_count);
        for i in 0..entry_count {
            if off + hash_size > data.len() {
                return Err(Error::Truncated);
            }
            let mut ekey = [0u8; 16];
            ekey.copy_from_slice(&data[off..off + hash_size]);
            off += hash_size;
            if off + 5 > data.len() {
                return Err(Error::Truncated);
            }
            let size = be40(data, off);
            off += 5;
            if off + 1 > data.len() {
                return Err(Error::Truncated);
            }
            let priority = data[off] as i8;
            off += 1;
            if has_checksum {
                off += 4;
            }
            off += flag_bytes;
            entries.push(DownloadEntry {
                ekey,
                size,
                priority: priority.wrapping_sub(base_priority),
                index: i,
            });
        }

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

        Ok(DownloadManifest {
            entries,
            tags,
            tag_masks,
        })
    }

    /// For every tag of `tags`, whether `e` has it.
    pub fn tags_of(&self, e: &DownloadEntry) -> Vec<bool> {
        self.tag_masks.iter().map(|m| bit_is_set(m, e.index)).collect()
    }

    /// Whether `entry` belongs to the named tag.
    pub fn entry_has_tag(&self, entry: &DownloadEntry, tag: &str) -> bool {
        let Some(i) = self.tags.iter().position(|t| t.name == tag) else {
            return false;
        };
        bit_is_set(&self.tag_masks[i], entry.index)
    }
}

/// Whether bit `index` (MSB-first within each byte) is set in a bitmask.
pub(crate) fn bit_is_set(mask: &[u8], index: usize) -> bool {
    let byte = index / 8;
    let bit = index % 8;
    byte < mask.len() && (mask[byte] & (0x80 >> bit)) != 0
}

/// Read a NUL-terminated string at `off`, advancing past the terminator.
pub(crate) fn read_cstring(data: &[u8], off: &mut usize) -> Result<String, Error> {
    let start = *off;
    while *off < data.len() && data[*off] != 0 {
        *off += 1;
    }
    if *off >= data.len() {
        return Err(Error::Truncated);
    }
    let s = String::from_utf8_lossy(&data[start..*off]).into_owned();
    *off += 1;
    Ok(s)
}
