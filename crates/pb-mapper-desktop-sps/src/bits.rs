//! The bits of an RBSP: a stretch kept as it was written (`Bits`),
//! Exp-Golomb reading (`Reader`) and writing (`Writer`), and the emulation
//! prevention bytes taken off and put back.

/// Bits copied as they were written: a stretch of an RBSP.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Bits {
    pub(super) bytes: Vec<u8>,
    pub(super) len: usize,
}

impl Bits {
    pub(super) fn zeros(len: usize) -> Self {
        Self {
            bytes: vec![0; len.div_ceil(8)],
            len,
        }
    }
    pub(super) fn push(&mut self, bit: bool) {
        if self.len.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if bit && let Some(byte) = self.bytes.last_mut() {
            *byte |= 0x80 >> (self.len % 8);
        }
        self.len += 1;
    }
    pub(super) fn get(&self, at: usize) -> bool {
        self.bytes
            .get(at / 8)
            .is_some_and(|byte| byte & (0x80 >> (at % 8)) != 0)
    }
}

/// Reads an RBSP bit by bit; `None` past its end.
pub(super) struct Reader<'a> {
    pub(super) data: &'a [u8],
    pub(super) at: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }
    pub(super) fn bit(&mut self) -> Option<bool> {
        let byte = self.data.get(self.at / 8)?;
        let bit = byte & (0x80 >> (self.at % 8)) != 0;
        self.at += 1;
        Some(bit)
    }
    /// `n` bits, at most 32, most significant first: `u(n)`.
    pub(super) fn bits(&mut self, n: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..n.min(32) {
            value = (value << 1) | u32::from(self.bit()?);
        }
        Some(value)
    }
    pub(super) fn byte(&mut self) -> Option<u8> {
        u8::try_from(self.bits(8)?).ok()
    }
    /// Read past `n` bits.
    pub(super) fn skip(&mut self, n: usize) -> Option<()> {
        let at = self.at.checked_add(n)?;
        if at > self.data.len().checked_mul(8)? {
            return None;
        }
        self.at = at;
        Some(())
    }
    /// An unsigned Exp-Golomb code: `ue(v)`, up to `u32::MAX - 1`.
    pub(super) fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let suffix = u64::from(self.bits(zeros)?);
        u32::try_from((1u64 << zeros) - 1 + suffix).ok()
    }
    /// A signed Exp-Golomb code: `se(v)`.
    pub(super) fn se(&mut self) -> Option<i32> {
        let code = i64::from(self.ue()?);
        let value = if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        };
        i32::try_from(value).ok()
    }
    /// The bits from `from` up to here, as they were written.
    pub(super) fn since(&self, from: usize) -> Bits {
        let mut bits = Bits::default();
        let mut source = Reader {
            data: self.data,
            at: from,
        };
        while source.at < self.at {
            match source.bit() {
                Some(bit) => bits.push(bit),
                None => break,
            }
        }
        bits
    }
    /// What is left is `rbsp_trailing_bits`: a 1, then 0s to the end.
    pub(super) fn trailing(mut self) -> Option<()> {
        if !self.bit()? {
            return None;
        }
        while let Some(bit) = self.bit() {
            if bit {
                return None;
            }
        }
        Some(())
    }
}

/// Writes an RBSP bit by bit.
#[derive(Default)]
pub(super) struct Writer {
    pub(super) bits: Bits,
}

impl Writer {
    pub(super) fn bit(&mut self, bit: bool) {
        self.bits.push(bit);
    }
    pub(super) fn bits(&mut self, n: u32, value: u32) {
        for shift in (0..n.min(32)).rev() {
            self.bit(value >> shift & 1 == 1);
        }
    }
    pub(super) fn ue(&mut self, value: u32) {
        let code = u64::from(value) + 1;
        let len = u64::BITS - code.leading_zeros();
        for _ in 1..len {
            self.bit(false);
        }
        for shift in (0..len).rev() {
            self.bit(code >> shift & 1 == 1);
        }
    }
    pub(super) fn se(&mut self, value: i32) {
        let value = i64::from(value);
        let code = if value > 0 { 2 * value - 1 } else { -2 * value };
        // A value `Reader::se` read fits: |value| < 2^31.
        self.ue(u32::try_from(code).unwrap_or(u32::MAX - 1));
    }
    pub(super) fn copy(&mut self, bits: &Bits) {
        for at in 0..bits.len {
            self.bit(bits.get(at));
        }
    }
    /// The RBSP, closed with `rbsp_trailing_bits`.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.bit(true);
        while !self.bits.len.is_multiple_of(8) {
            self.bit(false);
        }
        self.bits.bytes
    }
}

/// A NAL unit's payload without its emulation prevention bytes: each 0x03
/// that follows two 0x00 bytes.
pub(super) fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        rbsp.push(byte);
    }
    rbsp
}

/// An RBSP as a NAL unit's payload: a 0x03 before any byte up to 0x03 that
/// follows two 0x00 bytes, so no start code appears inside it.
pub(super) fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(rbsp.len() + rbsp.len() / 64 + 1);
    let mut zeros = 0;
    for &byte in rbsp {
        if zeros >= 2 && byte <= 3 {
            payload.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        payload.push(byte);
    }
    payload
}
