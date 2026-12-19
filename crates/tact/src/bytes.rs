//! Big/little-endian integer helpers. Callers must bounds-check before calling.

pub(crate) fn be16(d: &[u8], o: usize) -> u16 {
    ((d[o] as u16) << 8) | (d[o + 1] as u16)
}

pub(crate) fn be32(d: &[u8], o: usize) -> u32 {
    ((d[o] as u32) << 24) | ((d[o + 1] as u32) << 16) | ((d[o + 2] as u32) << 8) | (d[o + 3] as u32)
}

pub(crate) fn be40(d: &[u8], o: usize) -> u64 {
    ((d[o] as u64) << 32)
        | ((d[o + 1] as u64) << 24)
        | ((d[o + 2] as u64) << 16)
        | ((d[o + 3] as u64) << 8)
        | (d[o + 4] as u64)
}

pub(crate) fn le32(d: &[u8], o: usize) -> u32 {
    (d[o] as u32) | ((d[o + 1] as u32) << 8) | ((d[o + 2] as u32) << 16) | ((d[o + 3] as u32) << 24)
}

/// Read `n` bytes (n <= 8) as a big-endian unsigned integer.
pub(crate) fn be_n(d: &[u8], o: usize, n: usize) -> u64 {
    let mut v = 0u64;
    for i in 0..n {
        v = (v << 8) | (d[o + i] as u64);
    }
    v
}
