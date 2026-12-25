//! Frame and protobuf primitives of the game-service protocol, hand-rolled and bounded.
use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;

pub(crate) const MAX_HEADER: usize = 8192;
pub(crate) const MAX_BODY: usize = 1_048_576;
pub(crate) const RESPONSE_SERVICE: u64 = 254;

#[derive(Debug, Clone)]
pub(crate) enum Value {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(Vec<u8>),
}

pub(crate) fn read_varint(d: &[u8], i: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..70).step_by(7) {
        let b = *d.get(*i).context("truncated varint")?;
        *i += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!("varint too long")
}

#[derive(Debug, Default)]
pub(crate) struct Msg {
    pub(crate) f: HashMap<u32, Vec<Value>>,
}

impl Msg {
    pub(crate) fn parse(d: &[u8]) -> Result<Msg> {
        if d.len() > MAX_BODY {
            bail!("message too large");
        }
        let mut f: HashMap<u32, Vec<Value>> = HashMap::new();
        let mut i = 0;
        while i < d.len() {
            let tag = read_varint(d, &mut i)?;
            let (num, wire) = ((tag >> 3) as u32, tag & 7);
            if num == 0 {
                bail!("field number 0");
            }
            let v = match wire {
                0 => Value::Varint(read_varint(d, &mut i)?),
                1 => {
                    let b = d.get(i..i + 8).context("truncated fixed64")?;
                    i += 8;
                    Value::Fixed64(u64::from_le_bytes(b.try_into()?))
                }
                2 => {
                    let n = read_varint(d, &mut i)? as usize;
                    let b = d.get(i..i.checked_add(n).context("length overflow")?).context("truncated bytes")?;
                    i += n;
                    Value::Bytes(b.to_vec())
                }
                5 => {
                    let b = d.get(i..i + 4).context("truncated fixed32")?;
                    i += 4;
                    Value::Fixed32(u32::from_le_bytes(b.try_into()?))
                }
                w => bail!("unsupported wire type {w}"),
            };
            f.entry(num).or_default().push(v);
        }
        Ok(Msg { f })
    }

    pub(crate) fn has(&self, n: u32) -> bool {
        self.f.contains_key(&n)
    }

    pub(crate) fn uint(&self, n: u32, default: Option<u64>) -> Result<u64> {
        match self.f.get(&n) {
            None => default.ok_or_else(|| anyhow!("missing field {n}")),
            Some(v) if v.len() == 1 => match &v[0] {
                Value::Varint(x) | Value::Fixed64(x) => Ok(*x),
                Value::Fixed32(x) => Ok(u64::from(*x)),
                Value::Bytes(_) => bail!("field {n} is not a number"),
            },
            Some(_) => bail!("field {n} repeated"),
        }
    }

    pub(crate) fn bytes(&self, n: u32) -> Result<&[u8]> {
        match self.f.get(&n).map(Vec::as_slice) {
            Some([Value::Bytes(b)]) => Ok(b),
            _ => bail!("field {n} is not a single byte string"),
        }
    }

    pub(crate) fn message(&self, n: u32) -> Result<Msg> {
        Msg::parse(self.bytes(n)?)
    }

    pub(crate) fn repeated_bytes(&self, n: u32) -> Result<Vec<&[u8]>> {
        self.f
            .get(&n)
            .map(|v| v.iter().map(|x| if let Value::Bytes(b) = x { Ok(b.as_slice()) } else { bail!("field {n} is not bytes") }).collect())
            .unwrap_or_else(|| Ok(vec![]))
    }
}

#[derive(Default)]
pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn varint_raw(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    pub(crate) fn varint(&mut self, field: u32, v: u64) {
        self.varint_raw(u64::from(field) << 3);
        self.varint_raw(v);
    }

    pub(crate) fn fixed64(&mut self, field: u32, v: u64) {
        self.varint_raw(u64::from(field) << 3 | 1);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn bytes(&mut self, field: u32, b: &[u8]) {
        self.varint_raw(u64::from(field) << 3 | 2);
        self.varint_raw(b.len() as u64);
        self.0.extend_from_slice(b);
    }

    pub(crate) fn string(&mut self, field: u32, s: &str) {
        self.bytes(field, s.as_bytes());
    }

    pub(crate) fn message(&mut self, field: u32, f: impl FnOnce(&mut Writer)) {
        let mut w = Writer::default();
        f(&mut w);
        self.bytes(field, &w.0);
    }
}

// ---------- frames ----------

#[derive(Debug)]
pub(crate) struct Header {
    pub(crate) method: u64,
    pub(crate) token: u64,
    pub(crate) size: usize,
    pub(crate) status: u64,
    pub(crate) hash: Option<u32>,
    pub(crate) service: u64,
    /// The server's own words for a failure, when it gives any.
    pub(crate) reason: Option<String>,
}

impl Header {
    pub(crate) fn parse(d: &[u8]) -> Result<Header> {
        let m = Msg::parse(d)?;
        for n in [1, 2, 3, 5, 6, 9, 11] {
            if m.has(n) {
                m.uint(n, None)?;
            }
        }
        let size = m.uint(5, Some(0))?;
        if size > MAX_BODY as u64 {
            bail!("frame body too large");
        }
        let hash = if m.has(11) { Some(u32::try_from(m.uint(11, None)?).context("service hash")?) } else { None };
        Ok(Header { service: m.uint(1, None)?, method: m.uint(2, Some(0))?, token: m.uint(3, None)?, size: size as usize, status: m.uint(6, Some(0))?, hash, reason: m.opt_string(20).ok().flatten().filter(|r| r.len() <= 200 && !r.chars().any(char::is_control)) })
    }

    pub(crate) fn is_response(&self) -> bool {
        self.service == RESPONSE_SERVICE
    }
}

pub(crate) fn frame(method: u64, token: u64, hash: Option<u32>, body: &[u8]) -> Vec<u8> {
    frame_with(method, token, hash, None, body)
}

/// A frame that also carries the connection's instance id (header field 13), which routed services use.
pub(crate) fn frame_with(method: u64, token: u64, hash: Option<u32>, ciid: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut h = Writer::default();
    h.varint(1, 0);
    h.varint(2, method);
    h.varint(3, token);
    h.varint(5, body.len() as u64);
    let mut hb = h.0;
    if let Some(hash) = hash {
        hb.push(11 << 3 | 5);
        hb.extend_from_slice(&hash.to_le_bytes());
    }
    if let Some(ciid) = ciid {
        let mut c = Writer::default();
        c.string(13, ciid);
        hb.extend_from_slice(&c.0);
    }
    let mut out = vec![(hb.len() >> 8) as u8, hb.len() as u8];
    out.extend_from_slice(&hb);
    out.extend_from_slice(body);
    out
}

/// The answer to the call that carried `token`.
pub(crate) fn reply(token: u64, status: u64, body: &[u8]) -> Vec<u8> {
    let mut h = Writer::default();
    h.varint(1, RESPONSE_SERVICE);
    h.varint(3, token);
    h.varint(5, body.len() as u64);
    if status != 0 {
        h.varint(6, status);
    }
    let mut out = vec![(h.0.len() >> 8) as u8, h.0.len() as u8];
    out.extend_from_slice(&h.0);
    out.extend_from_slice(body);
    out
}

impl Msg {
    pub(crate) fn opt_uint(&self, n: u32) -> Result<Option<u64>> {
        if self.has(n) { self.uint(n, None).map(Some) } else { Ok(None) }
    }

    pub(crate) fn opt_bytes(&self, n: u32) -> Result<Option<&[u8]>> {
        if self.has(n) { self.bytes(n).map(Some) } else { Ok(None) }
    }

    pub(crate) fn opt_string(&self, n: u32) -> Result<Option<String>> {
        self.opt_bytes(n)?.map(|b| std::str::from_utf8(b).map(str::to_string).with_context(|| format!("field {n} is not text"))).transpose()
    }

    pub(crate) fn opt_message(&self, n: u32) -> Result<Option<Msg>> {
        self.opt_bytes(n)?.map(Msg::parse).transpose()
    }

    pub(crate) fn messages(&self, n: u32) -> Result<Vec<Msg>> {
        self.repeated_bytes(n)?.into_iter().map(Msg::parse).collect()
    }
}
