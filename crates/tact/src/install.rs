//! INSTALL manifest ("IN" magic), versions 1 and 2. Input is BLTE-decoded.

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
        if !matches!(data[2], 1 | 2) {
            return Err(Error::UnsupportedVersion {
                what: "install",
                version: data[2],
            });
        }
        let hash_size = data[3] as usize;
        let tag_count = be16(data, 4) as usize;
        let entry_count = be32(data, 6) as usize;
        // Version 2 has a content key size, a second entry count and an unknown byte here.
        let mut off = if data[2] == 2 { 16 } else { 10 };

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
            // Version 2 adds a byte for the kind of file, which nothing here needs.
            off += usize::from(data[2] == 2);
            entries.push(InstallEntry {
                name,
                ckey,
                size,
                index: i,
            });
        }

        if data[2] == 2 && off != data.len() {
            return Err(Error::Truncated);
        }
        Ok(InstallManifest {
            entries,
            tags,
            tag_masks,
        })
    }

    /// For every tag of `tags`, whether `e` has it.
    pub fn tags_of(&self, e: &InstallEntry) -> Vec<bool> {
        self.tag_masks.iter().map(|m| bit_is_set(m, e.index)).collect()
    }

    /// Whether `e` belongs to the named tag.
    pub fn entry_has_tag(&self, e: &InstallEntry, tag: &str) -> bool {
        let Some(i) = self.tags.iter().position(|t| t.name == tag) else {
            return false;
        };
        bit_is_set(&self.tag_masks[i], e.index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_2_has_one_more_byte_per_file() {
        let mut v2 = b"IN\x02\x10\0\x01\0\0\0\x02\x14\0\0\0\0\0Windows\0\0\x01\x40".to_vec();
        for (name, size) in [("a.exe", 7u32), ("b.dll", 9)] {
            v2.extend(name.as_bytes());
            v2.push(0);
            v2.extend([size as u8; 16]);
            v2.extend(size.to_be_bytes());
            v2.push(1);
        }
        let m = InstallManifest::parse(&v2).unwrap();
        assert_eq!(m.entries.iter().map(|e| (e.name.as_str(), e.ckey[0], e.size, m.entry_has_tag(e, "Windows"))).collect::<Vec<_>>(), [("a.exe", 7, 7, false), ("b.dll", 9, 9, true)]);
        assert!(InstallManifest::parse(&v2[..v2.len() - 1]).is_err());
        v2.push(0);
        assert!(InstallManifest::parse(&v2).is_err(), "another layout than expected");
    }
}
