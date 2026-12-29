//! bnet-casc: read, append, and rewrite the local CASC storage under a
//! Blizzard game's `Data/data` directory (journal `.idx` + `data.NNN` archives
//! + `shmem`). No game shared-memory locking is performed (see report).
//!
//! Layout facts (verified against a real WoW 12.1.7 fixture):
//! * `.idx` (v7): 0x00 u32 header_hash_size(=0x10); 0x04 u32 header_hash =
//!   hashlittle2(header,0,0).pc; 0x08 u16 revision(7); 0x0a bucket; 0x0b flags;
//!   0x0c size_bytes(4); 0x0d offset_bytes(5); 0x0e key_bytes(9);
//!   0x0f offset_bits(30); 0x10 u64 archive_total_size_max; 0x18 8B pad;
//!   0x20 u32 entries_size; 0x24 u32 entries_hash = chained hashlittle2(.pc)
//!   over the entries; 0x28 entries; zero-padded to a 2 MiB multiple. The game
//!   adds its latest changes unsorted in the padding: `IdxFile::merge_updates`.
//! * entry (18B): key[9] | 5-byte big-endian (archive<<30 | offset) | size u32
//!   LE (blob size incl. 30-byte local header). Entries sorted by key.
//! * bucket = xor of 9 key bytes, folded: (x & 0xf) ^ (x >> 4).
//! * data.NNN record: 30-byte local header (ekey[16] byte-reversed, size u32
//!   LE, flags u16 (1,0 = data-less cross-link), checksum_a u32 =
//!   hashlittle(first 22 bytes, 0x3D6BE971), checksum_b u32 position-dependent
//!   table xor) then the raw BLTE blob.
//! * shmem: 0x00 block_type(4|5); 0x04 next_block; 0x08 path[0x100]; 0x110
//!   16 x u32 LE idx versions; then a free-space table we empty.
//! * ekey = md5 of the first `header_size` bytes of the BLTE blob (header_size
//!   = BE u32 at blob offset 4; whole blob when 0).

#![forbid(unsafe_code)]

mod idx;
mod jenkins;
mod shmem;
mod storage;

pub use idx::{bucket_of, IdxEntry, IdxFile};
pub use shmem::Shmem;
pub use storage::{Storage, Update};

/// A full 16-byte encoded key.
pub type EKey = [u8; 16];

/// Errors produced while reading, appending to, or rewriting local storage.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The partial archive does not contain the requested blob.
    #[error("archive is truncated and does not contain the blob")]
    Truncated,
    /// No entry carries this key prefix.
    #[error("no entry for key")]
    NotFound,
    /// A structure on disk failed validation.
    #[error("corrupt data: {0}")]
    Corrupt(String),
    /// Files in the data directory do not agree with each other.
    #[error("inconsistent storage: {0}")]
    Inconsistent(String),
    /// A call was made with an argument that cannot be stored.
    #[error("invalid argument: {0}")]
    Invalid(String),
}
