use super::crc::crc16;

#[derive(Clone, Copy)]
pub(super) enum FrameErr {
    NeedMore,
    Invalid(&'static str),
}

pub(super) struct BitCursor<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

impl<'a> BitCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.bit_count <= 32 && self.byte_pos + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[self.byte_pos],
                self.data[self.byte_pos + 1],
                self.data[self.byte_pos + 2],
                self.data[self.byte_pos + 3],
            ]);
            self.bit_buf |= u64::from(word) << (32 - self.bit_count);
            self.bit_count += 32;
            self.byte_pos += 4;
            return;
        }
        while self.bit_count <= 56 && self.byte_pos < self.data.len() {
            self.bit_buf |= u64::from(self.data[self.byte_pos]) << (56 - self.bit_count);
            self.bit_count += 8;
            self.byte_pos += 1;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u32, FrameErr> {
        if n == 0 {
            return Ok(0);
        }
        if self.bit_count < n {
            self.refill();
            if self.bit_count < n {
                return Err(FrameErr::NeedMore);
            }
        }
        let val = (self.bit_buf >> (64 - n)) as u32;
        self.bit_buf = if n >= 64 { 0 } else { self.bit_buf << n };
        self.bit_count -= n;
        Ok(val)
    }

    #[inline]
    fn read_signed(&mut self, n: u32) -> Result<i32, FrameErr> {
        let raw = self.read_bits(n)?;
        let shift = 32 - n;
        Ok(((raw << shift) as i32) >> shift)
    }

    fn read_unary(&mut self) -> Result<u32, FrameErr> {
        let mut q = 0u32;
        loop {
            if self.bit_count == 0 {
                self.refill();
                if self.bit_count == 0 {
                    return Err(FrameErr::NeedMore);
                }
            }
            let lz = self.bit_buf.leading_zeros();
            if lz < self.bit_count {
                q = q
                    .checked_add(lz)
                    .ok_or(FrameErr::Invalid("Rice quotient overflow."))?;
                let consume = lz + 1;
                self.bit_buf = if consume == 64 {
                    0
                } else {
                    self.bit_buf << consume
                };
                self.bit_count -= consume;
                return Ok(q);
            }
            q = q
                .checked_add(self.bit_count)
                .ok_or(FrameErr::Invalid("Rice quotient overflow."))?;
            self.bit_buf = 0;
            self.bit_count = 0;
        }
    }

    fn align_zero_checked(&mut self) -> Result<usize, FrameErr> {
        let rem = self.bit_count % 8;
        if rem > 0 {
            let pad = self.bit_buf >> (64 - rem);
            if pad != 0 {
                return Err(FrameErr::Invalid("Non-zero FLAC frame padding bits."));
            }
            self.bit_buf <<= rem;
            self.bit_count -= rem;
        }
        Ok(self.byte_pos - (self.bit_count / 8) as usize)
    }
}

fn decode_rice_partition(
    cursor: &mut BitCursor<'_>,
    k: u32,
    dst: &mut [i32],
) -> Result<(), FrameErr> {
    let mut buf = cursor.bit_buf;
    let mut cnt = cursor.bit_count;
    let mut pos = cursor.byte_pos;
    let data = cursor.data;
    for slot in dst.iter_mut() {
        if cnt < 32 && pos + 4 <= data.len() {
            let word = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
            buf |= u64::from(word) << (32 - cnt);
            cnt += 32;
            pos += 4;
        }
        let lz = buf.leading_zeros();
        let q = if lz < cnt {
            let consume = lz + 1;
            buf = if consume == 64 { 0 } else { buf << consume };
            cnt -= consume;
            lz
        } else {
            cursor.bit_buf = 0;
            cursor.bit_count = 0;
            cursor.byte_pos = pos;
            let q = cnt
                .checked_add(cursor.read_unary()?)
                .ok_or(FrameErr::Invalid("Rice quotient overflow."))?;
            buf = cursor.bit_buf;
            cnt = cursor.bit_count;
            pos = cursor.byte_pos;
            q
        };
        if u64::from(q)
            .checked_shl(k)
            .is_none_or(|v| v > u64::from(u32::MAX))
        {
            return Err(FrameErr::Invalid("Rice residual overflow."));
        }
        let rem = if k == 0 {
            0
        } else {
            if cnt < k {
                cursor.bit_buf = buf;
                cursor.bit_count = cnt;
                cursor.byte_pos = pos;
                cursor.refill();
                buf = cursor.bit_buf;
                cnt = cursor.bit_count;
                pos = cursor.byte_pos;
                if cnt < k {
                    return Err(FrameErr::NeedMore);
                }
            }
            let r = (buf >> (64 - k)) as u32;
            buf <<= k;
            cnt -= k;
            r
        };
        let folded = (q << k) | rem;
        *slot = ((folded >> 1) as i32) ^ -((folded & 1) as i32);
    }
    cursor.bit_buf = buf;
    cursor.bit_count = cnt;
    cursor.byte_pos = pos;
    Ok(())
}

fn decode_residual(
    cursor: &mut BitCursor<'_>,
    order: usize,
    dst: &mut [i32],
) -> Result<(), FrameErr> {
    let pbits = match cursor.read_bits(2)? {
        0 => 4u32,
        1 => 5,
        _ => {
            return Err(FrameErr::Invalid(
                "Unsupported FLAC residual coding method.",
            ));
        }
    };
    let escape = (1u32 << pbits) - 1;
    let po = cursor.read_bits(4)?;
    let partitions = 1usize << po;
    let block_size = dst.len();
    if !block_size.is_multiple_of(partitions) {
        return Err(FrameErr::Invalid(
            "FLAC block size is not divisible by partition count.",
        ));
    }
    let part_len = block_size >> po;
    if part_len < order || (po > 0 && part_len == order) {
        return Err(FrameErr::Invalid(
            "FLAC Rice partition is shorter than predictor order.",
        ));
    }
    let mut at = order;
    for p in 0..partitions {
        let count = if p == 0 { part_len - order } else { part_len };
        let k = cursor.read_bits(pbits)?;
        if k == escape {
            let width = cursor.read_bits(5)?;
            if width == 0 {
                dst[at..at + count].fill(0);
            } else {
                for slot in &mut dst[at..at + count] {
                    *slot = cursor.read_signed(width)?;
                }
            }
        } else {
            decode_rice_partition(cursor, k, &mut dst[at..at + count])?;
        }
        at += count;
    }
    Ok(())
}

fn decode_subframe(
    cursor: &mut BitCursor<'_>,
    sub_bps: u32,
    dst: &mut [i32],
) -> Result<(), FrameErr> {
    if cursor.read_bits(1)? != 0 {
        return Err(FrameErr::Invalid(
            "The FLAC subframe header padding bit is non-zero.",
        ));
    }
    let stype = cursor.read_bits(6)?;
    let wasted = if cursor.read_bits(1)? == 0 {
        0
    } else {
        cursor.read_unary()? + 1
    };
    if wasted >= sub_bps {
        return Err(FrameErr::Invalid(
            "FLAC subframe wasted bits exceed sample depth.",
        ));
    }
    let eff_bps = sub_bps - wasted;
    let n = dst.len();
    match stype {
        0 => dst.fill(cursor.read_signed(eff_bps)?),
        1 => {
            for slot in dst.iter_mut() {
                *slot = cursor.read_signed(eff_bps)?;
            }
        }
        8..=12 => {
            let order = (stype - 8) as usize;
            if order > n {
                return Err(FrameErr::Invalid("FLAC FIXED order exceeds block size."));
            }
            for slot in &mut dst[..order] {
                *slot = cursor.read_signed(eff_bps)?;
            }
            decode_residual(cursor, order, dst)?;
            reconstruct_fixed(order, dst);
        }
        32..=63 => {
            let order = (stype - 31) as usize;
            if order > n {
                return Err(FrameErr::Invalid("FLAC LPC order exceeds block size."));
            }
            for slot in &mut dst[..order] {
                *slot = cursor.read_signed(eff_bps)?;
            }
            let prec_minus_1 = cursor.read_bits(4)?;
            if prec_minus_1 == 15 {
                return Err(FrameErr::Invalid("FLAC QLP precision is reserved."));
            }
            let precision = prec_minus_1 + 1;
            let shift = cursor.read_signed(5)?;
            if shift < 0 {
                return Err(FrameErr::Invalid("FLAC QLP shift cannot be negative."));
            }
            let mut coeffs = [0i32; 32];
            for c in &mut coeffs[..order] {
                *c = cursor.read_signed(precision)?;
            }
            decode_residual(cursor, order, dst)?;
            reconstruct_lpc(&coeffs[..order], shift as u32, dst);
        }
        _ => return Err(FrameErr::Invalid("Reserved FLAC subframe type.")),
    }
    if wasted > 0 {
        for s in dst.iter_mut() {
            *s = s.wrapping_shl(wasted);
        }
    }
    Ok(())
}

fn reconstruct_fixed(order: usize, dst: &mut [i32]) {
    let n = dst.len();
    match order {
        0 => {}
        1 => {
            for i in 1..n {
                dst[i] = dst[i].wrapping_add(dst[i - 1]);
            }
        }
        2 => {
            for i in 2..n {
                let pred = dst[i - 1].wrapping_mul(2).wrapping_sub(dst[i - 2]);
                dst[i] = dst[i].wrapping_add(pred);
            }
        }
        3 => {
            for i in 3..n {
                let pred = dst[i - 1]
                    .wrapping_mul(3)
                    .wrapping_sub(dst[i - 2].wrapping_mul(3))
                    .wrapping_add(dst[i - 3]);
                dst[i] = dst[i].wrapping_add(pred);
            }
        }
        _ => {
            for i in 4..n {
                let pred = dst[i - 1]
                    .wrapping_mul(4)
                    .wrapping_sub(dst[i - 2].wrapping_mul(6))
                    .wrapping_add(dst[i - 3].wrapping_mul(4))
                    .wrapping_sub(dst[i - 4]);
                dst[i] = dst[i].wrapping_add(pred);
            }
        }
    }
}

fn reconstruct_lpc(coeffs: &[i32], shift: u32, dst: &mut [i32]) {
    let order = coeffs.len();
    for i in order..dst.len() {
        let mut sum = 0i64;
        for (k, &c) in coeffs.iter().enumerate() {
            sum += i64::from(c) * i64::from(dst[i - 1 - k]);
        }
        dst[i] = dst[i].wrapping_add((sum >> shift) as i32);
    }
}

pub(super) fn decode_frame_payload(
    data: &[u8],
    header_len: usize,
    block_size: usize,
    assignment: u8,
    channels: usize,
    base_bps: u32,
    ch_bufs: &mut [Vec<i32>],
) -> Result<usize, FrameErr> {
    for buf in &mut ch_bufs[..channels] {
        buf.resize(block_size, 0);
    }
    let mut cursor = BitCursor::new(&data[header_len..]);
    for (c, buf) in ch_bufs[..channels].iter_mut().enumerate() {
        let side = (assignment == 8 && c == 1)
            || (assignment == 9 && c == 0)
            || (assignment == 10 && c == 1);
        decode_subframe(
            &mut cursor,
            base_bps + u32::from(side),
            &mut buf[..block_size],
        )?;
    }
    let subframes_end = cursor.align_zero_checked()?;
    let frame_body_end = header_len + subframes_end;
    if data.len() < frame_body_end + 2 {
        return Err(FrameErr::NeedMore);
    }
    let expected_crc = u16::from_be_bytes([data[frame_body_end], data[frame_body_end + 1]]);
    if crc16(&data[..frame_body_end]) != expected_crc {
        return Err(FrameErr::Invalid("The FLAC frame CRC-16 does not match."));
    }
    decorrelate_stereo(assignment, block_size, ch_bufs);
    Ok(frame_body_end + 2)
}

fn decorrelate_stereo(assignment: u8, n: usize, ch_bufs: &mut [Vec<i32>]) {
    if !matches!(assignment, 8..=10) {
        return;
    }
    let [c0, c1, ..] = ch_bufs else {
        return;
    };
    match assignment {
        8 => {
            for (l, s) in c0[..n].iter().zip(c1[..n].iter_mut()) {
                *s = l.wrapping_sub(*s);
            }
        }
        9 => {
            for (s, r) in c0[..n].iter_mut().zip(c1[..n].iter()) {
                *s = s.wrapping_add(*r);
            }
        }
        _ => {
            for (l, r) in c0[..n].iter_mut().zip(c1[..n].iter_mut()) {
                let mid = i64::from(*l);
                let side = i64::from(*r);
                let sum = (mid << 1) | (side & 1);
                *l = ((sum + side) >> 1) as i32;
                *r = ((sum - side) >> 1) as i32;
            }
        }
    }
}
