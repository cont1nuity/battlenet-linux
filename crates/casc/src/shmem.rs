//! The `shmem` shared-memory file: header with storage path, the 16 live
//! `.idx` versions, and a table of free space in the archives.

use crate::Error;

/// Offset of the 16 x u32 little-endian idx versions.
const VERSIONS_OFFSET: usize = 0x110;
/// Minimum length of a valid header (through the version table).
const HEADER_LEN: usize = 0x150;

/// Size and offset (u32 each) of the free-space table.
const FREE_TABLE: usize = 0x108;

/// Raw `shmem` bytes plus access to the 16 idx versions. Everything else is
/// preserved byte-for-byte so `parse -> to_bytes` is the identity and updates
/// only touch the version words and the free-space table.
#[derive(Debug, Clone, PartialEq)]
pub struct Shmem {
    bytes: Vec<u8>,
}

impl Shmem {
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_LEN {
            return Err(Error::Corrupt("shmem shorter than header".into()));
        }
        let block_type = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if block_type != 4 && block_type != 5 {
            return Err(Error::Corrupt(format!(
                "shmem bad block type {block_type}"
            )));
        }
        Ok(Shmem {
            bytes: bytes.to_vec(),
        })
    }

    pub fn versions(&self) -> [u32; 16] {
        let mut v = [0u32; 16];
        for (i, slot) in v.iter_mut().enumerate() {
            let o = VERSIONS_OFFSET + i * 4;
            *slot = u32::from_le_bytes([
                self.bytes[o],
                self.bytes[o + 1],
                self.bytes[o + 2],
                self.bytes[o + 3],
            ]);
        }
        v
    }

    pub fn set_versions(&mut self, v: [u32; 16]) {
        for (i, ver) in v.iter().enumerate() {
            let o = VERSIONS_OFFSET + i * 4;
            self.bytes[o..o + 4].copy_from_slice(&ver.to_le_bytes());
        }
    }

    /// Empties the free-space table. Its writers put new data where it says, and it does not know of ours.
    pub fn clear_free_space(&mut self) {
        let word = |o: usize| u32::from_le_bytes([self.bytes[o], self.bytes[o + 1], self.bytes[o + 2], self.bytes[o + 3]]) as usize;
        let (size, at) = (word(FREE_TABLE), word(FREE_TABLE + 4));
        // The table starts with its type, 1, and the number of its entries.
        if at >= HEADER_LEN && at.saturating_add(size) <= self.bytes.len() && size > 8 && word(at) == 1 {
            self.bytes[at + 4..at + size].fill(0);
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}
