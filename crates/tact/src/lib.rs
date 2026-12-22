//! Parsers for Blizzard TACT/CASC distribution file formats (BLTE, configs,
//! encoding table, CDN archive indexes, download/install manifests).

pub mod archive_index;
pub mod blte;
pub mod config;
pub mod download;
pub mod encoding;
pub mod install;

mod bytes;

use thiserror::Error;

/// Compute an md5 digest as a plain byte array.
pub(crate) fn md5_digest(data: &[u8]) -> [u8; 16] {
    use md5::Digest;
    md5::Md5::digest(data).into()
}

/// A 16-byte content key (ckey) or encoding key (ekey); an md5 digest.
pub type Key = [u8; 16];

/// Errors produced while parsing TACT files.
#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid hex key `{0}`")]
    InvalidHexKey(String),
    #[error("unexpected end of input")]
    Truncated,
    #[error("invalid magic, expected `{expected}`")]
    InvalidMagic { expected: &'static str },
    #[error("unsupported BLTE encoding mode {mode:#04x}")]
    Unsupported { mode: u8 },
    #[error("encrypted with key {0:016X}, which this launcher did not get; Blizzard most likely gives it only to accounts that own the game")]
    Encrypted(u64),
    #[error("unsupported {what} version {version}")]
    UnsupportedVersion { what: &'static str, version: u8 },
    #[error("BLTE chunk {index} checksum mismatch")]
    ChunkChecksum { index: usize },
    #[error("BLTE chunk {index} decoded {got} bytes, expected {expected}")]
    ChunkSize {
        index: usize,
        got: usize,
        expected: usize,
    },
    #[error("unsupported BLTE table format {0:#04x}")]
    TableFormat(u8),
    #[error("encoding key mismatch")]
    EkeyMismatch,
    #[error("zlib decompression failed")]
    Zlib,
    #[error("config missing required key `{0}`")]
    MissingKey(&'static str),
    #[error("invalid integer value `{0}`")]
    InvalidInteger(String),
    #[error("archive index footer hash mismatch")]
    FooterHashMismatch,
    #[error("archive index block {0} hash mismatch")]
    BlockHashMismatch(usize),
    #[error("archive index unsupported offset size {0}")]
    UnsupportedOffsetSize(u8),
    #[error("archive index unsupported hash size {0}")]
    UnsupportedHashSize(u8),
    #[error("integer out of range")]
    Overflow,
}

/// Parse a 32-character (lower or upper case) hex string into a [`Key`].
pub fn parse_hex_key(s: &str) -> Result<Key, Error> {
    let b = s.as_bytes();
    if b.len() != 32 {
        return Err(Error::InvalidHexKey(s.to_string()));
    }
    let mut key = [0u8; 16];
    for i in 0..16 {
        let hi = hex_val(b[i * 2]).ok_or_else(|| Error::InvalidHexKey(s.to_string()))?;
        let lo = hex_val(b[i * 2 + 1]).ok_or_else(|| Error::InvalidHexKey(s.to_string()))?;
        key[i] = (hi << 4) | lo;
    }
    Ok(key)
}

/// Format a [`Key`] as a lowercase hex string.
pub fn hex_key(key: &Key) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(32);
    for &b in key {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
