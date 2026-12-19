//! ENcoding table ("EN" magic): maps content keys (ckey) to encoding keys
//! (ekey) plus the ekey -> espec/size table. Input is the BLTE-decoded file.

use crate::bytes::{be16, be32, be40};
use crate::{Error, Key};

struct CKeyEntry {
    ckey: Key,
    decoded_size: u64,
    ekeys: Vec<Key>,
}

struct EKeyEntry {
    ekey: Key,
    espec_index: u32,
    encoded_size: u64,
}

/// A parsed encoding table (ckey -> ekeys and ekey -> espec).
pub struct EncodingFile {
    ckey_entries: Vec<CKeyEntry>,
    ekey_entries: Vec<EKeyEntry>,
    espec_strings: Vec<String>,
}

impl EncodingFile {
    pub fn parse(data: &[u8]) -> Result<Self, Error> {
        if data.len() < 22 {
            return Err(Error::Truncated);
        }
        if &data[..2] != b"EN" {
            return Err(Error::InvalidMagic { expected: "EN" });
        }
        if data[2] != 1 {
            return Err(Error::UnsupportedVersion {
                what: "encoding",
                version: data[2],
            });
        }
        let hc = data[3] as usize;
        let he = data[4] as usize;
        let ck_page_size = (be16(data, 5) as usize) << 10;
        let ek_page_size = (be16(data, 7) as usize) << 10;
        let ck_page_count = be32(data, 9) as usize;
        let ek_page_count = be32(data, 13) as usize;
        let espec_size = be32(data, 18) as usize;

        let mut off = 22;
        let espec_end = off + espec_size;
        if espec_end > data.len() {
            return Err(Error::Truncated);
        }
        let espec_strings = split_nul(&data[off..espec_end]);
        off = espec_end;

        // Page index for each table is `page_count * (key + 16-byte md5)`; skip it.
        off = off
            .checked_add(ck_page_count.checked_mul(hc + 16).ok_or(Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        let mut ckey_entries = Vec::new();
        for _ in 0..ck_page_count {
            let end = off
                .checked_add(ck_page_size)
                .ok_or(Error::Overflow)?;
            if end > data.len() {
                return Err(Error::Truncated);
            }
            parse_ckey_page(&data[off..end], hc, he, &mut ckey_entries)?;
            off = end;
        }

        off = off
            .checked_add(ek_page_count.checked_mul(he + 16).ok_or(Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        let mut ekey_entries = Vec::new();
        for _ in 0..ek_page_count {
            let end = off
                .checked_add(ek_page_size)
                .ok_or(Error::Overflow)?;
            if end > data.len() {
                return Err(Error::Truncated);
            }
            parse_ekey_page(&data[off..end], he, &mut ekey_entries)?;
            off = end;
        }

        ckey_entries.sort_unstable_by_key(|e| e.ckey);
        ekey_entries.sort_unstable_by_key(|e| e.ekey);
        Ok(EncodingFile {
            ckey_entries,
            ekey_entries,
            espec_strings,
        })
    }

    /// Decoded size and the encoding keys for a content key, if present.
    pub fn ekeys_for_ckey(&self, ckey: &Key) -> Option<(u64, &[Key])> {
        let i = self.ckey_entries.binary_search_by(|e| e.ckey.cmp(ckey)).ok()?;
        let e = &self.ckey_entries[i];
        Some((e.decoded_size, &e.ekeys))
    }

    /// Encoding-spec string and encoded size for an encoding key, if present.
    pub fn ekey_info(&self, ekey: &Key) -> Option<(&str, u64)> {
        let i = self.ekey_entries.binary_search_by(|e| e.ekey.cmp(ekey)).ok()?;
        let e = &self.ekey_entries[i];
        let espec = self.espec_strings.get(e.espec_index as usize)?;
        Some((espec, e.encoded_size))
    }

    /// Number of content keys in the table.
    pub fn ckey_count(&self) -> usize {
        self.ckey_entries.len()
    }
}

fn split_nul(b: &[u8]) -> Vec<String> {
    b.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn parse_ckey_page(page: &[u8], hc: usize, he: usize, out: &mut Vec<CKeyEntry>) -> Result<(), Error> {
    let mut p = 0;
    while p < page.len() {
        let key_count = page[p] as usize;
        if key_count == 0 {
            break; // zero padding to the page boundary
        }
        let entry_size = 1 + 5 + hc + he * key_count;
        if p + entry_size > page.len() {
            return Err(Error::Truncated);
        }
        let decoded_size = be40(page, p + 1);
        let mut ckey = [0u8; 16];
        ckey.copy_from_slice(&page[p + 6..p + 6 + hc]);
        let mut ekeys = Vec::with_capacity(key_count);
        for i in 0..key_count {
            let mut ek = [0u8; 16];
            ek.copy_from_slice(&page[p + 6 + hc + he * i..p + 6 + hc + he * (i + 1)]);
            ekeys.push(ek);
        }
        out.push(CKeyEntry {
            ckey,
            decoded_size,
            ekeys,
        });
        p += entry_size;
    }
    Ok(())
}

fn parse_ekey_page(page: &[u8], he: usize, out: &mut Vec<EKeyEntry>) -> Result<(), Error> {
    let mut p = 0;
    while p < page.len() {
        if p + he > page.len() {
            return Err(Error::Truncated);
        }
        if page[p..p + he].iter().all(|&b| b == 0) {
            break; // zero padding to the page boundary
        }
        let entry_size = he + 4 + 5;
        if p + entry_size > page.len() {
            return Err(Error::Truncated);
        }
        let mut ekey = [0u8; 16];
        ekey.copy_from_slice(&page[p..p + he]);
        let espec_index = be32(page, p + he);
        let encoded_size = be40(page, p + he + 4);
        out.push(EKeyEntry {
            ekey,
            espec_index,
            encoded_size,
        });
        p += entry_size;
    }
    Ok(())
}
