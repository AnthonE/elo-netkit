//! LSB-first bit packing over caller buffers.
//!
//! Overflowing writes and reads do not panic. The writer stops and records the overflow; the reader
//! returns zeros and records it. Callers check [`BitWriter::overflowed`] or [`BitReader::overflowed`]
//! once at the end, which keeps the hot encode path free of per-field error plumbing.

/// Writes bit fields into a borrowed byte buffer.
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    bit_pos: usize,
    overflow: bool,
}

impl<'a> BitWriter<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, bit_pos: 0, overflow: false }
    }

    /// Writes the low `bits` bits of `value` (`bits` ≤ 32).
    #[inline]
    pub fn write_bits(&mut self, value: u32, bits: u32) {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return;
        }
        if self.overflow || self.bit_pos + bits as usize > self.buf.len() * 8 {
            self.overflow = true;
            return;
        }
        // The field lands in at most five bytes (32 bits after up to 7 already used in the first):
        // merge it with the first byte's used bits as one word and store the word whole. What it
        // stores past the field is unwritten yet, so zeros there harm nothing.
        let byte = self.bit_pos >> 3;
        let offset = (self.bit_pos & 7) as u32;
        let used = if offset == 0 { 0 } else { u64::from(self.buf[byte]) & ((1u64 << offset) - 1) };
        let word = used | (u64::from(value) & ((1u64 << bits) - 1)) << offset;
        match self.buf.get_mut(byte..byte + 8) {
            Some(dst) => dst.copy_from_slice(&word.to_le_bytes()),
            None => {
                let n = (offset + bits).div_ceil(8) as usize;
                for (i, b) in self.buf[byte..byte + n].iter_mut().enumerate() {
                    *b = (word >> (8 * i)) as u8;
                }
            }
        }
        self.bit_pos += bits as usize;
    }

    #[inline]
    pub fn write_bool(&mut self, b: bool) {
        self.write_bits(u32::from(b), 1);
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.write_bits(u32::from(v), 8);
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.write_bits(u32::from(v), 16);
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.write_bits(v, 32);
    }

    /// Raw IEEE-754 bits (lossless).
    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.write_bits(v.to_bits(), 32);
    }

    /// Signed value in two's complement over `bits` bits.
    #[inline]
    pub fn write_i32(&mut self, v: i32, bits: u32) {
        self.write_bits(v as u32, bits);
    }

    pub fn bits_written(&self) -> usize {
        self.bit_pos
    }

    pub fn bits_remaining(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.bit_pos)
    }

    /// Bytes touched so far (rounded up).
    pub fn bytes_written(&self) -> usize {
        self.bit_pos.div_ceil(8)
    }

    pub fn overflowed(&self) -> bool {
        self.overflow
    }
}

/// Reads bit fields from a borrowed byte slice.
pub struct BitReader<'a> {
    buf: &'a [u8],
    bit_pos: usize,
    overflow: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, bit_pos: 0, overflow: false }
    }

    /// Reads `bits` bits (≤ 32). Past the end it returns 0 and marks the reader overflowed.
    #[inline]
    pub fn read_bits(&mut self, bits: u32) -> u32 {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return 0;
        }
        if self.overflow || self.bit_pos + bits as usize > self.buf.len() * 8 {
            self.overflow = true;
            return 0;
        }
        // As the writer: the field is in the word of the eight bytes from its first.
        let byte = self.bit_pos >> 3;
        let offset = (self.bit_pos & 7) as u32;
        // (Whole where there are eight; the last few of a buffer a byte at a time.)
        let src = &self.buf[byte..];
        let word = match src.first_chunk::<8>() {
            Some(whole) => u64::from_le_bytes(*whole),
            None => src.iter().rev().fold(0, |w, b| w << 8 | u64::from(*b)),
        };
        self.bit_pos += bits as usize;
        ((word >> offset) & ((1u64 << bits) - 1)) as u32
    }

    #[inline]
    pub fn read_bool(&mut self) -> bool {
        self.read_bits(1) != 0
    }

    #[inline]
    pub fn read_u8(&mut self) -> u8 {
        self.read_bits(8) as u8
    }

    #[inline]
    pub fn read_u16(&mut self) -> u16 {
        self.read_bits(16) as u16
    }

    #[inline]
    pub fn read_u32(&mut self) -> u32 {
        self.read_bits(32)
    }

    #[inline]
    pub fn read_f32(&mut self) -> f32 {
        f32::from_bits(self.read_bits(32))
    }

    /// Two's-complement signed value over `bits` bits.
    #[inline]
    pub fn read_i32(&mut self, bits: u32) -> i32 {
        let raw = self.read_bits(bits);
        if bits == 32 {
            return raw as i32;
        }
        let shift = 32 - bits;
        ((raw << shift) as i32) >> shift
    }

    pub fn bits_read(&self) -> usize {
        self.bit_pos
    }

    pub fn bits_remaining(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.bit_pos)
    }

    pub fn overflowed(&self) -> bool {
        self.overflow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_mixed_widths() {
        let mut buf = [0xAAu8; 64];
        let mut w = BitWriter::new(&mut buf);
        w.write_bits(5, 3);
        w.write_bits(0xdead_beef, 32);
        w.write_bool(true);
        w.write_i32(-5, 7);
        w.write_f32(-1.25);
        w.write_bits(0x3ff, 10);
        assert!(!w.overflowed());
        let n = w.bytes_written();
        let mut r = BitReader::new(&buf[..n]);
        assert_eq!(r.read_bits(3), 5);
        assert_eq!(r.read_bits(32), 0xdead_beef);
        assert!(r.read_bool());
        assert_eq!(r.read_i32(7), -5);
        assert_eq!(r.read_f32(), -1.25);
        assert_eq!(r.read_bits(10), 0x3ff);
        assert!(!r.overflowed());
    }

    #[test]
    fn every_width_at_every_offset_round_trips_to_the_last_byte() {
        for len in [5usize, 9, 13] {
            for lead in 0..8u32 {
                for bits in 1..=32u32 {
                    if (lead + bits) as usize > len * 8 {
                        continue;
                    }
                    let mut buf = [0x5Au8; 16];
                    let v = 0x9E37_79B9u32.rotate_left(bits + lead) & (u32::MAX >> (32 - bits));
                    let mut w = BitWriter::new(&mut buf[..len]);
                    w.write_bits(0x7F, lead);
                    w.write_bits(v, bits);
                    assert!(!w.overflowed());
                    assert_eq!(buf[len..], [0x5A; 16][len..], "nothing past the buffer's end");
                    let mut r = BitReader::new(&buf[..len]);
                    let lead_back = if lead == 0 { 0 } else { 0x7F & (u32::MAX >> (32 - lead)) };
                    assert_eq!(r.read_bits(lead), lead_back);
                    assert_eq!(r.read_bits(bits), v, "{bits} bits after {lead} in {len} bytes");
                }
            }
        }
    }

    #[test]
    fn overflow_is_sticky_and_safe() {
        let mut buf = [0u8; 2];
        let mut w = BitWriter::new(&mut buf);
        w.write_bits(0xffff, 16);
        w.write_bits(1, 1);
        assert!(w.overflowed());
        let mut r = BitReader::new(&buf[..1]);
        assert_eq!(r.read_bits(16), 0);
        assert!(r.overflowed());
    }
}
