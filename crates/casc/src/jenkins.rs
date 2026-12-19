//! Jenkins lookup3 `hashlittle` / `hashlittle2` (Bob Jenkins' public-domain
//! code), ported to Rust. CASC uses these for the `.idx` guarded blocks and
//! for the data-file header checksums.

fn mix(a: u32, b: u32, c: u32) -> (u32, u32, u32) {
    let mut a = a;
    let mut b = b;
    let mut c = c;
    a = a.wrapping_sub(c);
    a ^= c.rotate_left(4);
    c = c.wrapping_add(b);
    b = b.wrapping_sub(a);
    b ^= a.rotate_left(6);
    a = a.wrapping_add(c);
    c = c.wrapping_sub(b);
    c ^= b.rotate_left(8);
    b = b.wrapping_add(a);
    a = a.wrapping_sub(c);
    a ^= c.rotate_left(16);
    c = c.wrapping_add(b);
    b = b.wrapping_sub(a);
    b ^= a.rotate_left(19);
    a = a.wrapping_add(c);
    c = c.wrapping_sub(b);
    c ^= b.rotate_left(4);
    b = b.wrapping_add(a);
    (a, b, c)
}

fn finalize(a: u32, b: u32, c: u32) -> (u32, u32, u32) {
    let mut a = a;
    let mut b = b;
    let mut c = c;
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(14));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(11));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(25));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(16));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(4));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(14));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(24));
    (a, b, c)
}

/// Little-endian u32 read that zero-pads reads past the end of `key`; the
/// caller masks the result to the bytes it actually wants (mirrors lookup3's
/// "read one word, mask the tail" trick).
fn read_le32(key: &[u8], off: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..4 {
        v |= (key.get(off + i).copied().unwrap_or(0) as u32) << (8 * i);
    }
    v
}

/// `hashlittle2`: returns `(pc, pb) = (c, b)` as lookup3's `hashlittle2()`.
/// The `.idx` header/entries guarded blocks store the `pc` value.
pub fn hashlittle2(key: &[u8], mut pc: u32, mut pb: u32) -> (u32, u32) {
    let length = key.len();
    let base = 0xdeadbeefu32
        .wrapping_add(length as u32)
        .wrapping_add(pc);
    let mut a = base;
    let mut b = base;
    let mut c = base.wrapping_add(pb);

    let mut k = 0;
    let mut len = length;
    while len > 12 {
        a = a.wrapping_add(read_le32(key, k));
        b = b.wrapping_add(read_le32(key, k + 4));
        c = c.wrapping_add(read_le32(key, k + 8));
        (a, b, c) = mix(a, b, c);
        k += 12;
        len -= 12;
    }

    match len {
        12 => {
            c = c.wrapping_add(read_le32(key, k + 8));
            b = b.wrapping_add(read_le32(key, k + 4));
            a = a.wrapping_add(read_le32(key, k));
        }
        11 => {
            c = c.wrapping_add(read_le32(key, k + 8) & 0x00ff_ffff);
            b = b.wrapping_add(read_le32(key, k + 4));
            a = a.wrapping_add(read_le32(key, k));
        }
        10 => {
            c = c.wrapping_add(read_le32(key, k + 8) & 0x0000_ffff);
            b = b.wrapping_add(read_le32(key, k + 4));
            a = a.wrapping_add(read_le32(key, k));
        }
        9 => {
            c = c.wrapping_add(read_le32(key, k + 8) & 0x0000_00ff);
            b = b.wrapping_add(read_le32(key, k + 4));
            a = a.wrapping_add(read_le32(key, k));
        }
        8 => {
            b = b.wrapping_add(read_le32(key, k + 4));
            a = a.wrapping_add(read_le32(key, k));
        }
        7 => {
            b = b.wrapping_add(read_le32(key, k + 4) & 0x00ff_ffff);
            a = a.wrapping_add(read_le32(key, k));
        }
        6 => {
            b = b.wrapping_add(read_le32(key, k + 4) & 0x0000_ffff);
            a = a.wrapping_add(read_le32(key, k));
        }
        5 => {
            b = b.wrapping_add(read_le32(key, k + 4) & 0x0000_00ff);
            a = a.wrapping_add(read_le32(key, k));
        }
        4 => {
            a = a.wrapping_add(read_le32(key, k));
        }
        3 => {
            a = a.wrapping_add(read_le32(key, k) & 0x00ff_ffff);
        }
        2 => {
            a = a.wrapping_add(read_le32(key, k) & 0x0000_ffff);
        }
        1 => {
            a = a.wrapping_add(read_le32(key, k) & 0x0000_00ff);
        }
        0 => {
            pc = c;
            pb = b;
            return (pc, pb);
        }
        _ => unreachable!(),
    }

    let (_a, b, c) = finalize(a, b, c);
    pc = c;
    pb = b;
    (pc, pb)
}

/// `hashlittle`: single 32-bit result (lookup3's `c` output).
pub fn hashlittle(key: &[u8], initval: u32) -> u32 {
    hashlittle2(key, initval, 0).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input() {
        assert_eq!(hashlittle(b"", 0), 0xdeadbeef);
        assert_eq!(hashlittle2(b"", 0, 0), (0xdeadbeef, 0xdeadbeef));
    }

    // Header block of the fixture's bucket-0 idx; header hash is hashlittle2's
    // `pc`, which equals hashlittle(.., 0) for a zero initval.
    #[test]
    fn fixture_header_hash() {
        let header = [
            0x07, 0x00, 0x00, 0x00, 0x04, 0x05, 0x09, 0x1e, 0x00, 0x00, 0x00, 0xc0, 0xff, 0x00,
            0x00, 0x00,
        ];
        assert_eq!(hashlittle2(&header, 0, 0).0, 0x1bc0046b);
        assert_eq!(hashlittle(&header, 0), 0x1bc0046b);
    }
}
