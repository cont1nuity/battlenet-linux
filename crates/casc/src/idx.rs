//! `.idx` journal parsing and serialization (CASC v2 index, revision 7).

use crate::jenkins;
use crate::Error;

/// Entry size in bytes: key(9) + offset(5) + size(4).
pub const ENTRY_SIZE: usize = 18;
/// The `.idx` file is zero-padded to a multiple of this size.
pub const INDEX_FILE_SIZE: usize = 0x20_0000; // 2 MiB
/// Number of header bytes hashed by the first guarded block.
const HEADER_HASH_SIZE: u32 = 0x10;

/// One `.idx` entry: a 9-byte ekey prefix plus the archive/offset/size of the
/// blob's local header inside a `data.NNN` archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdxEntry {
    pub key: [u8; 9],
    pub archive: u16,
    pub offset: u32,
    pub size: u32,
}

/// The bucket index for a 9-byte key: xor the 9 bytes, then fold nibbles.
pub fn bucket_of(key9: &[u8; 9]) -> u8 {
    let x = key9.iter().fold(0u8, |acc, b| acc ^ b);
    (x & 0xf) ^ (x >> 4)
}

/// A parsed `.idx` file. `version` comes from the file name, not the contents;
/// `parse` leaves it 0 and the caller fills it in.
#[derive(Debug, Clone)]
pub struct IdxFile {
    pub bucket: u8,
    pub version: u32,
    pub entries: Vec<IdxEntry>,
    // Header fields needed to re-serialize byte-identically.
    pub revision: u16,
    pub flags: u8,
    pub size_bytes: u8,
    pub offset_bytes: u8,
    pub key_bytes: u8,
    pub offset_bits: u8,
    pub archive_total_size_max: u64,
    /// Raw bytes after the entries block (padding plus any stale tail data the
    /// game left behind), preserved verbatim so parse -> to_bytes is identity.
    pub tail: Vec<u8>,
}

fn u16_le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        b[o],
        b[o + 1],
        b[o + 2],
        b[o + 3],
        b[o + 4],
        b[o + 5],
        b[o + 6],
        b[o + 7],
    ])
}

impl IdxFile {
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < 0x28 {
            return Err(Error::Corrupt("idx shorter than header".into()));
        }
        let header_hash_size = u32_le(bytes, 0);
        let header_hash = u32_le(bytes, 4);
        if header_hash_size != HEADER_HASH_SIZE {
            return Err(Error::Corrupt(format!(
                "unsupported header hash size {header_hash_size}"
            )));
        }
        let revision = u16_le(bytes, 8);
        let bucket = bytes[0x0a];
        let flags = bytes[0x0b];
        let size_bytes = bytes[0x0c];
        let offset_bytes = bytes[0x0d];
        let key_bytes = bytes[0x0e];
        let offset_bits = bytes[0x0f];
        let archive_total_size_max = u64_le(bytes, 0x10);

        if revision != 7 || flags != 0 {
            return Err(Error::Corrupt(format!(
                "bad revision/flags ({revision:#x}, {flags:#x})"
            )));
        }
        if size_bytes != 4 || offset_bytes != 5 || key_bytes != 9 {
            return Err(Error::Corrupt(format!(
                "unsupported entry spec {size_bytes}/{offset_bytes}/{key_bytes}"
            )));
        }

        // First guarded block: hash over the 16-byte header that follows it.
        let calc = jenkins::hashlittle2(&bytes[0x08..0x18], 0, 0).0;
        if calc != header_hash {
            return Err(Error::Corrupt("header hash mismatch".into()));
        }

        let entries_size = u32_le(bytes, 0x20) as usize;
        let entries_hash = u32_le(bytes, 0x24);
        if !entries_size.is_multiple_of(ENTRY_SIZE) {
            return Err(Error::Corrupt("entries size not a multiple of 18".into()));
        }
        if 0x28 + entries_size > bytes.len() {
            return Err(Error::Corrupt("entries block truncated".into()));
        }
        let count = entries_size / ENTRY_SIZE;

        // Second guarded block: chained hashlittle2 over each entry, storing pc.
        let mut pc = 0u32;
        let mut pb = 0u32;
        for i in 0..count {
            let e = &bytes[0x28 + i * ENTRY_SIZE..0x28 + (i + 1) * ENTRY_SIZE];
            let (npc, npb) = jenkins::hashlittle2(e, pc, pb);
            pc = npc;
            pb = npb;
        }
        if pc != entries_hash {
            return Err(Error::Corrupt("entries hash mismatch".into()));
        }

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let e = &bytes[0x28 + i * ENTRY_SIZE..0x28 + (i + 1) * ENTRY_SIZE];
            let mut key = [0u8; 9];
            key.copy_from_slice(&e[0..9]);
            let raw = u64::from_be_bytes([0, 0, 0, e[9], e[10], e[11], e[12], e[13]]);
            let archive = (raw >> offset_bits) as u16;
            let offset = (raw & ((1u64 << offset_bits) - 1)) as u32;
            let size = u32_le(e, 14);
            entries.push(IdxEntry {
                key,
                archive,
                offset,
                size,
            });
        }

        // Preserve everything after the entries block (padding and any stale
        // tail) so the round trip is byte-identical.
        let tail = bytes[0x28 + entries_size..].to_vec();

        Ok(IdxFile {
            bucket,
            version: 0,
            entries,
            revision,
            flags,
            size_bytes,
            offset_bytes,
            key_bytes,
            offset_bits,
            archive_total_size_max,
            tail,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        // Header (16 bytes, at 0x08) covered by the first guarded block.
        let mut header = Vec::with_capacity(0x10);
        header.extend_from_slice(&self.revision.to_le_bytes());
        header.push(self.bucket);
        header.push(self.flags);
        header.push(self.size_bytes);
        header.push(self.offset_bytes);
        header.push(self.key_bytes);
        header.push(self.offset_bits);
        header.extend_from_slice(&self.archive_total_size_max.to_le_bytes());
        debug_assert_eq!(header.len(), 0x10);
        let header_hash = jenkins::hashlittle2(&header, 0, 0).0;

        // Entries block.
        let entries_size = (self.entries.len() * ENTRY_SIZE) as u32;
        let mut entries_bytes = Vec::with_capacity(self.entries.len() * ENTRY_SIZE);
        for e in &self.entries {
            entries_bytes.extend_from_slice(&e.key);
            let raw = ((e.archive as u64) << self.offset_bits) | (e.offset as u64);
            entries_bytes.extend_from_slice(&raw.to_be_bytes()[3..8]);
            entries_bytes.extend_from_slice(&e.size.to_le_bytes());
        }
        let mut pc = 0u32;
        let mut pb = 0u32;
        for e in entries_bytes.as_chunks::<ENTRY_SIZE>().0 {
            let (npc, npb) = jenkins::hashlittle2(e, pc, pb);
            pc = npc;
            pb = npb;
        }
        let entries_hash = pc;

        let mut out = Vec::with_capacity(0x28 + entries_bytes.len());
        out.extend_from_slice(&HEADER_HASH_SIZE.to_le_bytes());
        out.extend_from_slice(&header_hash.to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&[0u8; 8]); // padding to 0x20
        out.extend_from_slice(&entries_size.to_le_bytes());
        out.extend_from_slice(&entries_hash.to_le_bytes());
        out.extend_from_slice(&entries_bytes);
        // Any stale tail data is reproduced verbatim; a freshly built index has
        // an empty tail and is instead zero-padded below.
        out.extend_from_slice(&self.tail);

        let padded = out.len().max(INDEX_FILE_SIZE).div_ceil(INDEX_FILE_SIZE) * INDEX_FILE_SIZE;
        out.resize(padded, 0);
        out
    }
}
