use super::lpc_simd::{
    LpcCandidate, MAX_LPC_ORDER, SimdKernel, WindowKind, build_window, compute_lpc_residuals,
    select_lpc_candidates,
};

const MAX_PARTITION_ORDER: u32 = 6;
const RICE4_MAX: u32 = 14;
const RICE5_MAX: u32 = 30;
const WINDOWS: [WindowKind; 2] = [WindowKind::Tukey50, WindowKind::Hann];

const CRC8_TABLE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

const CRC16_TABLE: [[u16; 256]; 8] = {
    let mut t = [[0u16; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
            bit += 1;
        }
        t[0][i] = crc;
        i += 1;
    }
    let mut slice = 1;
    while slice < 8 {
        let mut b = 0;
        while b < 256 {
            let prev = t[slice - 1][b];
            t[slice][b] = (prev << 8) ^ t[0][(prev >> 8) as usize];
            b += 1;
        }
        slice += 1;
    }
    t
};

pub(super) fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |crc, &b| CRC8_TABLE[(crc ^ b) as usize])
}

pub(super) fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let hi = ((crc >> 8) as u8 ^ c[0]) as usize;
        let lo = ((crc & 0xFF) as u8 ^ c[1]) as usize;
        crc = CRC16_TABLE[7][hi]
            ^ CRC16_TABLE[6][lo]
            ^ CRC16_TABLE[5][c[2] as usize]
            ^ CRC16_TABLE[4][c[3] as usize]
            ^ CRC16_TABLE[3][c[4] as usize]
            ^ CRC16_TABLE[2][c[5] as usize]
            ^ CRC16_TABLE[1][c[6] as usize]
            ^ CRC16_TABLE[0][c[7] as usize];
    }
    for &b in chunks.remainder() {
        crc = (crc << 8) ^ CRC16_TABLE[0][((crc >> 8) as u8 ^ b) as usize];
    }
    crc
}

pub(super) struct BitWriter {
    pub(super) out: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    pub(super) fn new() -> Self {
        Self { out: Vec::new(), buf: 0, bits: 0 }
    }

    pub(super) fn clear(&mut self) {
        self.out.clear();
        self.buf = 0;
        self.bits = 0;
    }

    #[inline]
    pub(super) fn write(&mut self, value: u64, count: u32) {
        debug_assert!((1..=63).contains(&count));
        debug_assert!(value >> count == 0);
        let total = self.bits + count;
        if total < 64 {
            self.buf |= value << (64 - total);
            self.bits = total;
        } else {
            let rem = total - 64;
            let word = self.buf | (value >> rem);
            self.out.extend_from_slice(&word.to_be_bytes());
            self.buf = if rem == 0 { 0 } else { value << (64 - rem) };
            self.bits = rem;
        }
    }

    #[inline]
    pub(super) fn write_signed(&mut self, value: i64, count: u32) {
        let mask = if count >= 64 { u64::MAX } else { (1u64 << count) - 1 };
        self.write(value as u64 & mask, count);
    }

    #[inline]
    fn write_rice(&mut self, folded: u64, k: u32) {
        let q = folded >> k;
        let rem = if k == 0 { 0 } else { folded & ((1u64 << k) - 1) };
        if q + 1 + u64::from(k) <= 56 {
            self.write((1u64 << k) | rem, q as u32 + 1 + k);
        } else {
            let mut left = q;
            while left >= 32 {
                self.write(0, 32);
                left -= 32;
            }
            self.write(1, left as u32 + 1);
            if k > 0 {
                self.write(rem, k);
            }
        }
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

#[derive(Clone, Copy)]
struct ResidualPlan {
    bits: u64,
    partition_order: u32,
    five_bit: bool,
    params: [u32; 64],
}

#[inline]
fn optimal_k_lzcnt(sum: u64, count: u64, max_k: u32) -> u32 {
    if sum == 0 || count == 0 {
        return 0;
    }
    let scaled = (sum * 5) / (8 * count);
    if scaled == 0 { 0 } else { (64 - scaled.leading_zeros()).min(max_k) }
}

#[inline]
fn exact_partition_bits(slice: &[u64], k: u32) -> u64 {
    let count = slice.len() as u64;
    let q_sum: u64 = slice.iter().map(|&v| v >> k).sum();
    count * u64::from(k + 1) + q_sum
}

#[inline]
fn best_k_around(slice: &[u64], k: u32) -> (u32, u64) {
    let count = slice.len() as u64;
    let (mut q0, mut q1, mut q2) = (0u64, 0u64, 0u64);
    let k_lo = k.saturating_sub(1);
    let k_hi = (k + 1).min(RICE5_MAX);
    for &v in slice {
        q0 += v >> k_lo;
        q1 += v >> k;
        q2 += v >> k_hi;
    }
    let mut best_k = k;
    let mut best_cost = count * u64::from(k + 1) + q1;
    let lo_cost = count * u64::from(k_lo + 1) + q0;
    if k > 0 && lo_cost < best_cost {
        best_k = k_lo;
        best_cost = lo_cost;
        while best_k > 0 {
            let c = exact_partition_bits(slice, best_k - 1);
            if c < best_cost { best_cost = c; best_k -= 1; } else { break; }
        }
        return (best_k, best_cost);
    }
    let hi_cost = count * u64::from(k_hi + 1) + q2;
    if k < RICE5_MAX && hi_cost < best_cost {
        best_k = k_hi;
        best_cost = hi_cost;
        while best_k < RICE5_MAX {
            let c = exact_partition_bits(slice, best_k + 1);
            if c < best_cost { best_cost = c; best_k += 1; } else { break; }
        }
    }
    (best_k, best_cost)
}

fn plan_residual(
    residual: &[i64],
    block_size: usize,
    order: usize,
    folded: &mut Vec<u64>,
    prefix: &mut Vec<u64>,
) -> Option<ResidualPlan> {
    if !residual.iter().all(|&v| v.unsigned_abs() <= i32::MAX as u64) {
        return None;
    }
    folded.clear();
    prefix.clear();
    prefix.push(0);
    let mut sum = 0u64;
    for &r in residual {
        let f = (r.wrapping_shl(1) ^ (r >> 63)) as u64;
        folded.push(f);
        sum += f;
        prefix.push(sum);
    }
    let mut max_po = MAX_PARTITION_ORDER.min(block_size.trailing_zeros());
    while max_po > 0 && (block_size >> max_po) <= order {
        max_po -= 1;
    }
    let mut best_po = 0u32;
    let mut best_est = u64::MAX;
    for po in 0..=max_po {
        let parts = 1usize << po;
        let part_len = block_size >> po;
        let (mut est4, mut est5) = (2u64 + 4 + 4 * parts as u64, 2u64 + 4 + 5 * parts as u64);
        for j in 0..parts {
            let start = if j == 0 { 0 } else { j * part_len - order };
            let end = (j + 1) * part_len - order;
            let count = (end - start) as u64;
            let s = prefix[end] - prefix[start];
            let k5 = optimal_k_lzcnt(s, count, RICE5_MAX);
            let k4 = k5.min(RICE4_MAX);
            let bias4 = if k4 == 0 { 0 } else { (count * ((1u64 << k4) - 1)) >> (k4 + 1) };
            let bias5 = if k5 == 0 { 0 } else { (count * ((1u64 << k5) - 1)) >> (k5 + 1) };
            est4 += count * u64::from(k4 + 1) + (s >> k4).saturating_sub(bias4);
            est5 += count * u64::from(k5 + 1) + (s >> k5).saturating_sub(bias5);
        }
        let est = est4.min(est5);
        if est < best_est {
            best_est = est;
            best_po = po;
        }
    }
    let parts = 1usize << best_po;
    let part_len = block_size >> best_po;
    let mut params = [0u32; 64];
    let mut total4 = 2u64 + 4 + 4 * parts as u64;
    let mut total5 = 2u64 + 4 + 5 * parts as u64;
    let mut max_k_used = 0u32;
    for (j, slot) in params[..parts].iter_mut().enumerate() {
        let start = if j == 0 { 0 } else { j * part_len - order };
        let end = (j + 1) * part_len - order;
        let slice = &folded[start..end];
        let k0 = optimal_k_lzcnt(prefix[end] - prefix[start], slice.len() as u64, RICE5_MAX);
        let (k, cost) = best_k_around(slice, k0);
        *slot = k;
        max_k_used = max_k_used.max(k);
        total5 += cost;
        total4 += if k <= RICE4_MAX { cost } else { exact_partition_bits(slice, RICE4_MAX) };
    }
    let five_bit = max_k_used > RICE4_MAX && total5 < total4;
    if !five_bit && max_k_used > RICE4_MAX {
        for slot in &mut params[..parts] {
            *slot = (*slot).min(RICE4_MAX);
        }
    }
    Some(ResidualPlan { bits: if five_bit { total5 } else { total4 }, partition_order: best_po, five_bit, params })
}

enum SubframeKind {
    Constant(i64),
    Verbatim(Vec<i64>),
    Fixed { order: usize, warmup: [i64; 4], residual: Vec<i64>, partitions: ResidualPlan },
    Lpc { order: usize, shift: u32, precision: u32, coeffs: [i64; MAX_LPC_ORDER], warmup: [i64; MAX_LPC_ORDER], residual: Vec<i64>, partitions: ResidualPlan },
}

struct SubframePlan {
    kind: SubframeKind,
    wasted: u32,
    depth: u32,
    cost: u64,
}

pub(super) struct WorkerScratch {
    kernel: SimdKernel,
    window_len: usize,
    windows: Vec<Vec<f64>>,
    windowed: Vec<f64>,
    lpc_cands: Vec<LpcCandidate>,
    folded: Vec<u64>,
    prefix: Vec<u64>,
    diff: Vec<i64>,
    shifted: Vec<i64>,
    cand_res: Vec<i64>,
    chan_bufs: Vec<Vec<i64>>,
    writer: BitWriter,
}

impl WorkerScratch {
    pub(super) fn new() -> Self {
        Self::with_kernel(SimdKernel::detect())
    }

    pub(super) fn with_kernel(kernel: SimdKernel) -> Self {
        Self {
            kernel,
            window_len: 0,
            windows: Vec::new(),
            windowed: Vec::new(),
            lpc_cands: Vec::with_capacity(8),
            folded: Vec::new(),
            prefix: Vec::new(),
            diff: Vec::new(),
            shifted: Vec::new(),
            cand_res: Vec::new(),
            chan_bufs: (0..8).map(|_| Vec::new()).collect(),
            writer: BitWriter::new(),
        }
    }

    fn ensure_windows(&mut self, len: usize) {
        if self.window_len != len {
            self.windows = WINDOWS.iter().map(|&k| build_window(k, len)).collect();
            self.window_len = len;
        }
    }
}

fn fixed_predict(prior: &[i64], order: usize) -> i64 {
    let at = prior.len();
    match order {
        0 => 0,
        1 => prior[at - 1],
        2 => prior[at - 1].wrapping_mul(2).wrapping_sub(prior[at - 2]),
        3 => prior[at - 1].wrapping_mul(3).wrapping_sub(prior[at - 2].wrapping_mul(3)).wrapping_add(prior[at - 3]),
        _ => prior[at - 1].wrapping_mul(4).wrapping_sub(prior[at - 2].wrapping_mul(6)).wrapping_add(prior[at - 3].wrapping_mul(4)).wrapping_sub(prior[at - 4]),
    }
}

fn plan_subframe(samples: &[i64], depth: u32, sc: &mut WorkerScratch) -> SubframePlan {
    let n = samples.len();
    if samples.iter().all(|&s| s == samples[0]) {
        return SubframePlan { kind: SubframeKind::Constant(samples[0]), wasted: 0, depth, cost: 8 + u64::from(depth) };
    }
    let or_all = samples.iter().fold(0i64, |acc, &s| acc | s);
    let wasted = or_all.trailing_zeros().min(depth - 1);
    let coded_bits = depth - wasted;
    let mut owned_shifted = Vec::new();
    let shifted_buf: &[i64] = if wasted == 0 {
        samples
    } else {
        owned_shifted = std::mem::take(&mut sc.shifted);
        owned_shifted.clear();
        owned_shifted.extend(samples.iter().map(|&s| s >> wasted));
        &owned_shifted
    };
    let header = 8 + u64::from(wasted);
    let mut best_kind: Option<SubframeKind> = None;
    let mut best_cost = header + n as u64 * u64::from(coded_bits);

    let max_fixed = 2.min(n - 1);
    sc.diff.clear();
    sc.diff.extend_from_slice(shifted_buf);
    let mut sums = [u64::MAX; 5];
    sums[0] = shifted_buf.iter().fold(0u64, |a, &v| a.saturating_add(v.unsigned_abs()));
    for order in 1..=max_fixed {
        for i in (order..n).rev() {
            sc.diff[i] = sc.diff[i].wrapping_sub(sc.diff[i - 1]);
        }
        sums[order] = sc.diff[order..].iter().fold(0u64, |a, &v| a.saturating_add(v.unsigned_abs()));
    }
    let mut ranked = [0usize, 1, 2, 3, 4];
    ranked[..=max_fixed].sort_by_key(|&o| (sums[o], o));
    for &order in ranked[..=max_fixed].iter().take(1) {
        sc.cand_res.clear();
        sc.cand_res.extend((order..n).map(|i| shifted_buf[i].wrapping_sub(fixed_predict(&shifted_buf[..i], order))));
        if let Some(partitions) = plan_residual(&sc.cand_res, n, order, &mut sc.folded, &mut sc.prefix) {
            let cost = header + order as u64 * u64::from(coded_bits) + partitions.bits;
            if cost < best_cost {
                let mut warmup = [0i64; 4];
                warmup[..order].copy_from_slice(&shifted_buf[..order]);
                best_cost = cost;
                best_kind = Some(SubframeKind::Fixed { order, warmup, residual: std::mem::take(&mut sc.cand_res), partitions });
            }
        }
    }
    if n > 1 {
        sc.ensure_windows(n);
        sc.lpc_cands.clear();
        for w in 0..sc.windows.len() {
            let window = std::mem::take(&mut sc.windows[w]);
            select_lpc_candidates(shifted_buf, &window, MAX_LPC_ORDER, coded_bits, &mut sc.windowed, &mut sc.lpc_cands, sc.kernel);
            sc.windows[w] = window;
        }
        for idx in 0..sc.lpc_cands.len() {
            let c = &sc.lpc_cands[idx];
            compute_lpc_residuals(shifted_buf, &c.coeffs[..c.order], c.shift, &mut sc.cand_res, sc.kernel);
            if let Some(partitions) = plan_residual(&sc.cand_res, n, c.order, &mut sc.folded, &mut sc.prefix) {
                let cost = header + c.order as u64 * u64::from(coded_bits) + 9 + c.order as u64 * u64::from(c.precision) + partitions.bits;
                if cost < best_cost {
                    let mut warmup = [0i64; MAX_LPC_ORDER];
                    warmup[..c.order].copy_from_slice(&shifted_buf[..c.order]);
                    best_cost = cost;
                    best_kind = Some(SubframeKind::Lpc {
                        order: c.order,
                        shift: c.shift,
                        precision: c.precision,
                        coeffs: c.coeffs,
                        warmup,
                        residual: std::mem::take(&mut sc.cand_res),
                        partitions,
                    });
                }
            }
        }
    }
    let kind = best_kind.unwrap_or_else(|| SubframeKind::Verbatim(shifted_buf.to_vec()));
    if wasted > 0 {
        sc.shifted = owned_shifted;
    }
    SubframePlan { kind, wasted, depth, cost: best_cost }
}

fn write_coded_number(w: &mut BitWriter, value: u64) {
    if value < 0x80 { w.write(value, 8); return; }
    let mut octets = 2u32;
    while octets < 7 && value >= 1u64 << (6 * (octets - 1) + (7 - octets)) { octets += 1; }
    let lead = (0xFFu64 << (8 - octets)) & 0xFF;
    w.write(lead | (value >> (6 * (octets - 1))), 8);
    for step in (0..octets - 1).rev() {
        w.write(0x80 | ((value >> (6 * step)) & 0x3F), 8);
    }
}

fn write_subframe(w: &mut BitWriter, plan: &SubframePlan, block_size: usize) {
    w.write(0, 1);
    let type_code = match &plan.kind {
        SubframeKind::Constant(_) => 0u64,
        SubframeKind::Verbatim(_) => 1,
        SubframeKind::Fixed { order, .. } => 8 + *order as u64,
        SubframeKind::Lpc { order, .. } => 31 + *order as u64,
    };
    w.write(type_code, 6);
    if plan.wasted == 0 { w.write(0, 1); } else { w.write(1, 1); w.write(1, plan.wasted); }
    let coded_bits = plan.depth - plan.wasted;
    match &plan.kind {
        SubframeKind::Constant(v) => w.write_signed(*v, coded_bits),
        SubframeKind::Verbatim(samples) => for &v in samples { w.write_signed(v, coded_bits); },
        SubframeKind::Fixed { order, warmup, residual, partitions } => {
            for &v in &warmup[..*order] { w.write_signed(v, coded_bits); }
            write_residual(w, residual, block_size, *order, partitions);
        }
        SubframeKind::Lpc { order, shift, precision, coeffs, warmup, residual, partitions } => {
            for &v in &warmup[..*order] { w.write_signed(v, coded_bits); }
            w.write(u64::from(*precision - 1), 4);
            w.write(u64::from(*shift), 5);
            for &c in &coeffs[..*order] { w.write_signed(c, *precision); }
            write_residual(w, residual, block_size, *order, partitions);
        }
    }
}

fn write_residual(w: &mut BitWriter, residual: &[i64], block_size: usize, order: usize, plan: &ResidualPlan) {
    w.write(u64::from(plan.five_bit), 2);
    w.write(u64::from(plan.partition_order), 4);
    let pbits = if plan.five_bit { 5 } else { 4 };
    let parts = 1usize << plan.partition_order;
    let part_len = block_size >> plan.partition_order;
    let mut at = 0usize;
    for (j, &k) in plan.params[..parts].iter().enumerate() {
        w.write(u64::from(k), pbits);
        let count = if j == 0 { part_len - order } else { part_len };
        for &r in &residual[at..at + count] {
            let f = (r.wrapping_shl(1) ^ (r >> 63)) as u64;
            w.write_rice(f, k);
        }
        at += count;
    }
}

pub(super) fn encode_frame(
    pcm: &[i32],
    channels: usize,
    bits: u32,
    sample_rate: u32,
    frame_index: u64,
    out: &mut Vec<u8>,
    sc: &mut WorkerScratch,
) {
    let n = pcm.len() / channels;
    for c in 0..channels {
        sc.chan_bufs[c].clear();
    }
    for frame in pcm.chunks_exact(channels) {
        for (c, &s) in frame.iter().enumerate() {
            sc.chan_bufs[c].push(i64::from(s));
        }
    }
    let (assignment, plans): (u8, Vec<SubframePlan>) = if channels == 2 {
        let [l_buf, r_buf, m_buf, s_buf, ..] = &mut sc.chan_bufs[..] else { unreachable!() };
        m_buf.clear();
        s_buf.clear();
        for (&l, &r) in l_buf.iter().zip(r_buf.iter()) {
            m_buf.push((l + r) >> 1);
            s_buf.push(l - r);
        }
        let l_samples = std::mem::take(&mut sc.chan_bufs[0]);
        let r_samples = std::mem::take(&mut sc.chan_bufs[1]);
        let m_samples = std::mem::take(&mut sc.chan_bufs[2]);
        let s_samples = std::mem::take(&mut sc.chan_bufs[3]);
        let pl = plan_subframe(&l_samples, bits, sc);
        let pr = plan_subframe(&r_samples, bits, sc);
        let pm = plan_subframe(&m_samples, bits, sc);
        let ps = plan_subframe(&s_samples, bits + 1, sc);
        sc.chan_bufs[0] = l_samples;
        sc.chan_bufs[1] = r_samples;
        sc.chan_bufs[2] = m_samples;
        sc.chan_bufs[3] = s_samples;
        let opts = [(pl.cost + pr.cost, 1u8), (pl.cost + ps.cost, 8), (ps.cost + pr.cost, 9), (pm.cost + ps.cost, 10)];
        let best = opts.iter().min_by_key(|x| x.0).unwrap().1;
        match best {
            1 => (1, vec![pl, pr]),
            8 => (8, vec![pl, ps]),
            9 => (9, vec![ps, pr]),
            _ => (10, vec![pm, ps]),
        }
    } else {
        let mut plans = Vec::with_capacity(channels);
        for c in 0..channels {
            let buf = std::mem::take(&mut sc.chan_bufs[c]);
            plans.push(plan_subframe(&buf, bits, sc));
            sc.chan_bufs[c] = buf;
        }
        ((channels - 1) as u8, plans)
    };
    sc.writer.clear();
    sc.writer.write(0b111_1111_1111_1100, 15);
    sc.writer.write(0, 1);
    let (size_code, size_tail) = match n {
        192 => (1, None), 576 => (2, None), 1152 => (3, None), 2304 => (4, None), 4608 => (5, None),
        256 => (8, None), 512 => (9, None), 1024 => (10, None), 2048 => (11, None), 4096 => (12, None),
        8192 => (13, None), 16384 => (14, None), 32768 => (15, None),
        _ if n <= 256 => (6, Some((n as u64 - 1, 8))),
        _ => (7, Some((n as u64 - 1, 16))),
    };
    sc.writer.write(size_code, 4);
    let sr_code = match sample_rate {
        88_200 => 1, 176_400 => 2, 192_000 => 3, 8_000 => 4, 16_000 => 5, 22_050 => 6,
        24_000 => 7, 32_000 => 8, 44_100 => 9, 48_000 => 10, 96_000 => 11, _ => 0,
    };
    sc.writer.write(sr_code, 4);
    sc.writer.write(u64::from(assignment), 4);
    let bps_code = match bits { 8 => 1, 12 => 2, 16 => 4, 20 => 5, 24 => 6, 32 => 7, _ => 0 };
    sc.writer.write(bps_code, 3);
    sc.writer.write(0, 1);
    write_coded_number(&mut sc.writer, frame_index);
    if let Some((val, width)) = size_tail { sc.writer.write(val, width); }
    sc.writer.align();
    let hcrc = crc8(&sc.writer.out);
    sc.writer.write(u64::from(hcrc), 8);
    for plan in &plans { write_subframe(&mut sc.writer, plan, n); }
    sc.writer.align();
    let fcrc = crc16(&sc.writer.out);
    sc.writer.write(u64::from(fcrc), 16);
    sc.writer.align();
    out.clear();
    out.extend_from_slice(&sc.writer.out);
}
