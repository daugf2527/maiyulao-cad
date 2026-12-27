//! Bit-level fixtures for legacy TArch records. TV payloads include any caller-supplied NUL.

pub(super) struct BitWriter {
    pub(super) bits: Vec<u8>,
}

impl BitWriter {
    pub(super) fn new() -> Self {
        Self { bits: Vec::new() }
    }

    pub(super) fn push_bits(&mut self, value: u64, count: usize) {
        for i in (0..count).rev() {
            self.bits.push(((value >> i) & 1) as u8);
        }
    }

    pub(super) fn push_zeros(&mut self, count: usize) {
        self.bits.resize(self.bits.len() + count, 0);
    }

    pub(super) fn push_u8(&mut self, b: u8) {
        self.push_bits(b as u64, 8);
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.push_u8(b);
        }
    }

    pub(super) fn push_raw_double(&mut self, v: f64) {
        self.push_bytes(&v.to_le_bytes());
    }

    pub(super) fn push_bit_double(&mut self, v: f64) {
        if v == 0.0 {
            self.push_bits(2, 2);
        } else if v == 1.0 {
            self.push_bits(1, 2);
        } else {
            self.push_bits(0, 2);
            self.push_raw_double(v);
        }
    }

    pub(super) fn push_bit_short(&mut self, v: u16) {
        if v == 0 {
            self.push_bits(2, 2);
        } else if v <= 255 {
            self.push_bits(1, 2);
            self.push_u8(v as u8);
        } else {
            self.push_bits(0, 2);
            self.push_bytes(&v.to_le_bytes());
        }
    }

    pub(super) fn push_tv(&mut self, bytes: &[u8]) {
        self.push_bit_short(bytes.len() as u16);
        self.push_bytes(bytes);
    }

    pub(super) fn push_bd3(&mut self, p: [f64; 3]) {
        for v in p {
            self.push_bit_double(v);
        }
    }

    pub(super) fn push_empty_tdb(&mut self, tag: u64) {
        self.push_bits(tag, 6);
        self.push_tv(b"TDBXDATAMAP_BLOCK_BEGIN_\0");
        self.push_tv(b"TDBXDATAMAP_BLOCK_END_\0");
    }

    pub(super) fn into_bytes(self) -> Vec<u8> {
        let mut out = vec![0u8; self.bits.len().div_ceil(8)];
        for (i, bit) in self.bits.iter().enumerate() {
            if *bit != 0 {
                out[i >> 3] |= 1 << (7 - (i & 7));
            }
        }
        out
    }
}
