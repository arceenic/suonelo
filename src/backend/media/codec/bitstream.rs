use super::crc::crc8;

pub(super) struct BitWriter<'a> {
    pub(super) out: &'a mut Vec<u8>,
    pub(super) buf: u64,
    pub(super) bits: u32,
}

impl<'a> BitWriter<'a> {
    pub(super) fn new(out: &'a mut Vec<u8>) -> Self {
        out.clear();
        Self {
            out,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    pub(super) fn write(&mut self, value: u64, count: u32) {
        write_bits_reg(self.out, &mut self.buf, &mut self.bits, value, count);
    }

    #[inline]
    pub(super) fn write_signed(&mut self, value: i32, count: u32) {
        let mask = if count >= 64 {
            u64::MAX
        } else {
            (1u64 << count) - 1
        };
        self.write((i64::from(value) as u64) & mask, count);
    }

    pub(super) fn align(&mut self) {
        if self.bits > 0 {
            let bytes = self.bits.div_ceil(8) as usize;
            self.out.extend_from_slice(&self.buf.to_be_bytes()[..bytes]);
            self.buf = 0;
            self.bits = 0;
        }
    }
}

#[inline(always)]
pub(super) fn write_bits_reg(
    out: &mut Vec<u8>,
    buf: &mut u64,
    bits: &mut u32,
    value: u64,
    count: u32,
) {
    debug_assert!((1..=63).contains(&count));
    debug_assert!(value >> count == 0);
    let total = *bits + count;
    if total < 64 {
        *buf |= value << (64 - total);
        *bits = total;
    } else {
        let rem = total - 64;
        let word = *buf | (value >> rem);
        out.extend_from_slice(&word.to_be_bytes());
        *buf = if rem == 0 { 0 } else { value << (64 - rem) };
        *bits = rem;
    }
}

#[inline(always)]
pub(super) fn write_rice_reg(
    out: &mut Vec<u8>,
    buf: &mut u64,
    bits: &mut u32,
    folded: u32,
    k: u32,
) {
    let q = folded >> k;
    let rem = if k == 0 {
        0
    } else {
        u64::from(folded & ((1u32 << k) - 1))
    };
    if u64::from(q) + 1 + u64::from(k) <= 56 {
        write_bits_reg(out, buf, bits, (1u64 << k) | rem, q + 1 + k);
    } else {
        let mut left = q;
        while left >= 32 {
            write_bits_reg(out, buf, bits, 0, 32);
            left -= 32;
        }
        write_bits_reg(out, buf, bits, 1, left + 1);
        if k > 0 {
            write_bits_reg(out, buf, bits, rem, k);
        }
    }
}

pub(super) fn write_coded_number(w: &mut BitWriter<'_>, value: u64) {
    if value < 0x80 {
        w.write(value, 8);
        return;
    }
    let mut octets = 2u32;
    while octets < 7 && value >= 1u64 << (6 * (octets - 1) + (7 - octets)) {
        octets += 1;
    }
    let lead = (0xFFu64 << (8 - octets)) & 0xFF;
    w.write(lead | (value >> (6 * (octets - 1))), 8);
    for step in (0..octets - 1).rev() {
        w.write(0x80 | ((value >> (6 * step)) & 0x3F), 8);
    }
}

pub(super) fn write_frame_header(
    w: &mut BitWriter<'_>,
    n: usize,
    sample_rate: u32,
    assignment: u8,
    bits: u32,
    frame_index: u64,
) {
    w.write(0b111_1111_1111_1100, 15);
    w.write(0, 1);
    let (size_code, size_tail) = match n {
        192 => (1, None),
        576 => (2, None),
        1152 => (3, None),
        2304 => (4, None),
        4608 => (5, None),
        256 => (8, None),
        512 => (9, None),
        1024 => (10, None),
        2048 => (11, None),
        4096 => (12, None),
        8192 => (13, None),
        16384 => (14, None),
        32768 => (15, None),
        _ if n <= 256 => (6, Some((n as u64 - 1, 8))),
        _ => (7, Some((n as u64 - 1, 16))),
    };
    w.write(size_code, 4);
    let sr_code = match sample_rate {
        88_200 => 1,
        176_400 => 2,
        192_000 => 3,
        8_000 => 4,
        16_000 => 5,
        22_050 => 6,
        24_000 => 7,
        32_000 => 8,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        _ => 0,
    };
    w.write(sr_code, 4);
    w.write(u64::from(assignment), 4);
    let bps_code = match bits {
        8 => 1,
        12 => 2,
        16 => 4,
        20 => 5,
        24 => 6,
        32 => 7,
        _ => 0,
    };
    w.write(bps_code, 3);
    w.write(0, 1);
    write_coded_number(w, frame_index);
    if let Some((val, width)) = size_tail {
        w.write(val, width);
    }
    w.align();
    let hcrc = crc8(w.out);
    w.write(u64::from(hcrc), 8);
}
