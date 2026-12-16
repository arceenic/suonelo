use std::sync::Arc;

use super::bitstream::{BitWriter, write_frame_header};
use super::crc::crc16;
use super::lpc_simd::{
    LpcCandidate, MAX_LPC_ORDER, SimdKernel, WindowKind, compute_lpc_residuals, get_window,
    select_lpc_candidates,
};
use super::rice::{ResidualPlan, plan_residual, write_residual};

const WINDOWS: [WindowKind; 2] = [WindowKind::Tukey50, WindowKind::Hann];

enum SubframeKind {
    Constant(i32),
    Verbatim(Vec<i32>),
    Fixed {
        order: usize,
        warmup: [i32; 4],
        residual: Vec<i32>,
        partitions: ResidualPlan,
    },
    Lpc {
        order: usize,
        shift: u32,
        precision: u32,
        coeffs: [i32; MAX_LPC_ORDER],
        warmup: [i32; MAX_LPC_ORDER],
        residual: Vec<i32>,
        partitions: ResidualPlan,
    },
}

impl SubframeKind {
    fn recycle_into(self, target: &mut Vec<i32>, pool: &mut Vec<Vec<i32>>) {
        match self {
            SubframeKind::Constant(_) => {}
            SubframeKind::Verbatim(mut buf)
            | SubframeKind::Fixed {
                residual: mut buf, ..
            }
            | SubframeKind::Lpc {
                residual: mut buf, ..
            } => {
                buf.clear();
                if target.capacity() == 0 && buf.capacity() > 0 {
                    *target = buf;
                } else if buf.capacity() > 0 && pool.len() < 8 {
                    pool.push(buf);
                }
            }
        }
    }
}

struct SubframePlan {
    kind: SubframeKind,
    wasted: u32,
    depth: u32,
    cost: u64,
}

impl SubframePlan {
    fn recycle(self, pool: &mut Vec<Vec<i32>>) {
        match self.kind {
            SubframeKind::Constant(_) => {}
            SubframeKind::Verbatim(mut buf)
            | SubframeKind::Fixed {
                residual: mut buf, ..
            }
            | SubframeKind::Lpc {
                residual: mut buf, ..
            } => {
                if buf.capacity() > 0 && pool.len() < 8 {
                    buf.clear();
                    pool.push(buf);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ChannelAnalysis {
    all_const: bool,
    or_all: i32,
    sums: [u64; 3],
}

pub(super) struct WorkerScratch {
    kernel: SimdKernel,
    window_len: usize,
    windows: [Arc<[f64]>; 2],
    windowed: Vec<f64>,
    lpc_cands: Vec<LpcCandidate>,
    folded: Vec<u32>,
    shifted: Vec<i32>,
    cand_res: Vec<i32>,
    res_pool: Vec<Vec<i32>>,
    stereo_ms: [Vec<i32>; 2],
}

impl WorkerScratch {
    pub(super) fn new() -> Self {
        Self::with_kernel(SimdKernel::detect())
    }

    pub(super) fn with_kernel(kernel: SimdKernel) -> Self {
        Self {
            kernel,
            window_len: 0,
            windows: [Arc::from([]), Arc::from([])],
            windowed: Vec::new(),
            lpc_cands: Vec::with_capacity(4),
            folded: Vec::new(),
            shifted: Vec::new(),
            cand_res: Vec::new(),
            res_pool: Vec::with_capacity(8),
            stereo_ms: [Vec::new(), Vec::new()],
        }
    }

    fn ensure_windows(&mut self, len: usize) {
        if self.window_len != len {
            self.windows = [get_window(WINDOWS[0], len), get_window(WINDOWS[1], len)];
            self.window_len = len;
        }
    }
}

fn analyze_single(samples: &[i32]) -> ChannelAnalysis {
    let first = samples[0];
    let mut all_const = true;
    let mut or_all = first;
    let mut sum0 = u64::from(first.unsigned_abs());
    let mut sum1 = 0u64;
    let mut sum2 = 0u64;
    if samples.len() == 1 {
        return ChannelAnalysis {
            all_const,
            or_all,
            sums: [sum0, 0, 0],
        };
    }
    let s1 = samples[1];
    all_const &= s1 == first;
    or_all |= s1;
    sum0 += u64::from(s1.unsigned_abs());
    let mut prev_s = s1;
    let mut prev_d1 = s1.wrapping_sub(first);
    sum1 += u64::from(prev_d1.unsigned_abs());
    for &s in &samples[2..] {
        all_const &= s == first;
        or_all |= s;
        let d1 = s.wrapping_sub(prev_s);
        let d2 = d1.wrapping_sub(prev_d1);
        sum0 += u64::from(s.unsigned_abs());
        sum1 += u64::from(d1.unsigned_abs());
        sum2 += u64::from(d2.unsigned_abs());
        prev_s = s;
        prev_d1 = d1;
    }
    ChannelAnalysis {
        all_const,
        or_all,
        sums: [sum0, sum1, sum2],
    }
}

fn fixed_sums_only(samples: &[i32]) -> [u64; 3] {
    let first = samples[0];
    let mut sum0 = u64::from(first.unsigned_abs());
    if samples.len() == 1 {
        return [sum0, 0, 0];
    }
    let s1 = samples[1];
    sum0 += u64::from(s1.unsigned_abs());
    let mut prev_s = s1;
    let mut prev_d1 = s1.wrapping_sub(first);
    let mut sum1 = u64::from(prev_d1.unsigned_abs());
    let mut sum2 = 0u64;
    for &s in &samples[2..] {
        let d1 = s.wrapping_sub(prev_s);
        let d2 = d1.wrapping_sub(prev_d1);
        sum0 += u64::from(s.unsigned_abs());
        sum1 += u64::from(d1.unsigned_abs());
        sum2 += u64::from(d2.unsigned_abs());
        prev_s = s;
        prev_d1 = d1;
    }
    [sum0, sum1, sum2]
}

fn compute_fixed_residuals(samples: &[i32], order: usize, out: &mut Vec<i32>) {
    let n = samples.len();
    out.resize(n - order, 0);
    match order {
        0 => out.copy_from_slice(samples),
        1 => {
            for (dst, win) in out.iter_mut().zip(samples.windows(2)) {
                *dst = win[1].wrapping_sub(win[0]);
            }
        }
        _ => {
            for (dst, win) in out.iter_mut().zip(samples.windows(3)) {
                let pred = win[1].wrapping_mul(2).wrapping_sub(win[0]);
                *dst = win[2].wrapping_sub(pred);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn search_lpc_candidates(
    shifted_buf: &[i32],
    coded_bits: u32,
    header: u64,
    sc: &mut WorkerScratch,
    best_cost: &mut u64,
    best_kind: &mut Option<SubframeKind>,
    best_res: &mut Vec<i32>,
) {
    let n = shifted_buf.len();
    sc.ensure_windows(n);
    sc.lpc_cands.clear();
    let w0 = Arc::clone(&sc.windows[0]);
    let w1 = Arc::clone(&sc.windows[1]);
    select_lpc_candidates(
        shifted_buf,
        &w0,
        MAX_LPC_ORDER,
        coded_bits,
        &mut sc.windowed,
        &mut sc.lpc_cands,
        sc.kernel,
    );
    select_lpc_candidates(
        shifted_buf,
        &w1,
        MAX_LPC_ORDER,
        coded_bits,
        &mut sc.windowed,
        &mut sc.lpc_cands,
        sc.kernel,
    );
    for c in &sc.lpc_cands {
        if !compute_lpc_residuals(
            shifted_buf,
            &c.coeffs[..c.order],
            c.shift,
            coded_bits,
            &mut sc.cand_res,
            sc.kernel,
        ) {
            continue;
        }
        if let Some(partitions) = plan_residual(&sc.cand_res, n, c.order, &mut sc.folded) {
            let cost = header
                + c.order as u64 * u64::from(coded_bits)
                + 9
                + c.order as u64 * u64::from(c.precision)
                + partitions.bits;
            if cost < *best_cost {
                let mut warmup = [0i32; MAX_LPC_ORDER];
                warmup[..c.order].copy_from_slice(&shifted_buf[..c.order]);
                *best_cost = cost;
                if let Some(prev) = best_kind.take() {
                    prev.recycle_into(best_res, &mut sc.res_pool);
                }
                let winning_res = std::mem::replace(&mut sc.cand_res, std::mem::take(best_res));
                *best_kind = Some(SubframeKind::Lpc {
                    order: c.order,
                    shift: c.shift,
                    precision: c.precision,
                    coeffs: c.coeffs,
                    warmup,
                    residual: winning_res,
                    partitions,
                });
            }
        }
    }
}

fn plan_subframe(
    samples: &[i32],
    depth: u32,
    analysis: ChannelAnalysis,
    sc: &mut WorkerScratch,
) -> SubframePlan {
    let n = samples.len();
    if analysis.all_const {
        return SubframePlan {
            kind: SubframeKind::Constant(samples[0]),
            wasted: 0,
            depth,
            cost: 8 + u64::from(depth),
        };
    }
    let wasted = (analysis.or_all as u32).trailing_zeros().min(depth - 1);
    let coded_bits = depth - wasted;
    let mut owned_shifted = Vec::new();
    let shifted_buf: &[i32] = if wasted == 0 {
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
    let mut best_res = sc.res_pool.pop().unwrap_or_default();

    let max_fixed = 2.min(n - 1);
    let sums = if wasted == 0 {
        analysis.sums
    } else {
        fixed_sums_only(shifted_buf)
    };
    let mut best_fixed_order = 0usize;
    let mut best_fixed_sum = sums[0];
    for (order, &sum) in sums.iter().enumerate().take(max_fixed + 1).skip(1) {
        if sum < best_fixed_sum {
            best_fixed_sum = sum;
            best_fixed_order = order;
        }
    }
    compute_fixed_residuals(shifted_buf, best_fixed_order, &mut sc.cand_res);
    if let Some(partitions) = plan_residual(&sc.cand_res, n, best_fixed_order, &mut sc.folded) {
        let cost = header + best_fixed_order as u64 * u64::from(coded_bits) + partitions.bits;
        if cost < best_cost {
            let mut warmup = [0i32; 4];
            warmup[..best_fixed_order].copy_from_slice(&shifted_buf[..best_fixed_order]);
            best_cost = cost;
            let winning_res = std::mem::replace(&mut sc.cand_res, std::mem::take(&mut best_res));
            best_kind = Some(SubframeKind::Fixed {
                order: best_fixed_order,
                warmup,
                residual: winning_res,
                partitions,
            });
        }
    }
    if n > 1 {
        search_lpc_candidates(
            shifted_buf,
            coded_bits,
            header,
            sc,
            &mut best_cost,
            &mut best_kind,
            &mut best_res,
        );
    }
    let kind = match best_kind {
        Some(k) => {
            if best_res.capacity() > 0 && sc.res_pool.len() < 8 {
                best_res.clear();
                sc.res_pool.push(best_res);
            }
            k
        }
        None => {
            best_res.clear();
            best_res.extend_from_slice(shifted_buf);
            SubframeKind::Verbatim(best_res)
        }
    };
    if wasted > 0 {
        sc.shifted = owned_shifted;
    }
    SubframePlan {
        kind,
        wasted,
        depth,
        cost: best_cost,
    }
}

fn write_subframe(w: &mut BitWriter<'_>, plan: &SubframePlan, block_size: usize) {
    w.write(0, 1);
    let type_code = match &plan.kind {
        SubframeKind::Constant(_) => 0u64,
        SubframeKind::Verbatim(_) => 1,
        SubframeKind::Fixed { order, .. } => 8 + *order as u64,
        SubframeKind::Lpc { order, .. } => 31 + *order as u64,
    };
    w.write(type_code, 6);
    if plan.wasted == 0 {
        w.write(0, 1);
    } else {
        w.write(1, 1);
        w.write(1, plan.wasted);
    }
    let coded_bits = plan.depth - plan.wasted;
    match &plan.kind {
        SubframeKind::Constant(v) => w.write_signed(*v, coded_bits),
        SubframeKind::Verbatim(samples) => {
            for &v in samples {
                w.write_signed(v, coded_bits);
            }
        }
        SubframeKind::Fixed {
            order,
            warmup,
            residual,
            partitions,
        } => {
            for &v in &warmup[..*order] {
                w.write_signed(v, coded_bits);
            }
            write_residual(w, residual, block_size, *order, partitions);
        }
        SubframeKind::Lpc {
            order,
            shift,
            precision,
            coeffs,
            warmup,
            residual,
            partitions,
        } => {
            for &v in &warmup[..*order] {
                w.write_signed(v, coded_bits);
            }
            w.write(u64::from(*precision - 1), 4);
            w.write(u64::from(*shift), 5);
            for &c in &coeffs[..*order] {
                w.write_signed(c, *precision);
            }
            write_residual(w, residual, block_size, *order, partitions);
        }
    }
}

fn stereo_ms_and_analyze(
    l_buf: &[i32],
    r_buf: &[i32],
    m_buf: &mut Vec<i32>,
    s_buf: &mut Vec<i32>,
) -> [ChannelAnalysis; 4] {
    let n = l_buf.len();
    m_buf.resize(n, 0);
    s_buf.resize(n, 0);
    let (l0, r0) = (l_buf[0], r_buf[0]);
    let (m0, s0) = ((l0 + r0) >> 1, l0 - r0);
    m_buf[0] = m0;
    s_buf[0] = s0;
    let first = [l0, r0, m0, s0];
    let mut const_flag = [true; 4];
    let mut or_acc = first;
    let mut sum0 = [0, 1, 2, 3].map(|c| u64::from(first[c].unsigned_abs()));
    let mut sum1 = [0u64; 4];
    let mut sum2 = [0u64; 4];
    if n == 1 {
        return std::array::from_fn(|c| ChannelAnalysis {
            all_const: true,
            or_all: or_acc[c],
            sums: [sum0[c], 0, 0],
        });
    }
    let (l1, r1) = (l_buf[1], r_buf[1]);
    let (m1, s1) = ((l1 + r1) >> 1, l1 - r1);
    m_buf[1] = m1;
    s_buf[1] = s1;
    let mut prev_s = [l1, r1, m1, s1];
    let mut prev_d1 = [0i32; 4];
    for c in 0..4 {
        let v = prev_s[c];
        const_flag[c] &= v == first[c];
        or_acc[c] |= v;
        sum0[c] += u64::from(v.unsigned_abs());
        prev_d1[c] = v.wrapping_sub(first[c]);
        sum1[c] += u64::from(prev_d1[c].unsigned_abs());
    }
    for (((&l, &r), md), sd) in l_buf[2..]
        .iter()
        .zip(r_buf[2..].iter())
        .zip(m_buf[2..].iter_mut())
        .zip(s_buf[2..].iter_mut())
    {
        let m = (l + r) >> 1;
        let s = l - r;
        *md = m;
        *sd = s;
        let vals = [l, r, m, s];
        for c in 0..4 {
            let v = vals[c];
            const_flag[c] &= v == first[c];
            or_acc[c] |= v;
            let d1 = v.wrapping_sub(prev_s[c]);
            let d2 = d1.wrapping_sub(prev_d1[c]);
            sum0[c] += u64::from(v.unsigned_abs());
            sum1[c] += u64::from(d1.unsigned_abs());
            sum2[c] += u64::from(d2.unsigned_abs());
            prev_s[c] = v;
            prev_d1[c] = d1;
        }
    }
    std::array::from_fn(|c| ChannelAnalysis {
        all_const: const_flag[c],
        or_all: or_acc[c],
        sums: [sum0[c], sum1[c], sum2[c]],
    })
}

pub(super) fn encode_frame_planar(
    chans: &[Vec<i32>],
    n: usize,
    bits: u32,
    sample_rate: u32,
    frame_index: u64,
    out: &mut Vec<u8>,
    sc: &mut WorkerScratch,
) {
    let channels = chans.len();
    if channels == 2 {
        let [m_samples, s_samples] = &mut sc.stereo_ms;
        let mut m_buf = std::mem::take(m_samples);
        let mut s_buf = std::mem::take(s_samples);
        let analyses =
            stereo_ms_and_analyze(&chans[0][..n], &chans[1][..n], &mut m_buf, &mut s_buf);
        let pl = plan_subframe(&chans[0][..n], bits, analyses[0], sc);
        let pr = plan_subframe(&chans[1][..n], bits, analyses[1], sc);
        let pm = plan_subframe(&m_buf, bits, analyses[2], sc);
        let ps = plan_subframe(&s_buf, bits + 1, analyses[3], sc);
        sc.stereo_ms[0] = m_buf;
        sc.stereo_ms[1] = s_buf;
        let opts = [
            (pl.cost + pr.cost, 1u8),
            (pl.cost + ps.cost, 8),
            (ps.cost + pr.cost, 9),
            (pm.cost + ps.cost, 10),
        ];
        let mut best = opts[0];
        for &opt in &opts[1..] {
            if opt.0 < best.0 {
                best = opt;
            }
        }
        let mut w = BitWriter::new(out);
        write_frame_header(&mut w, n, sample_rate, best.1, bits, frame_index);
        match best.1 {
            1 => {
                write_subframe(&mut w, &pl, n);
                write_subframe(&mut w, &pr, n);
            }
            8 => {
                write_subframe(&mut w, &pl, n);
                write_subframe(&mut w, &ps, n);
            }
            9 => {
                write_subframe(&mut w, &ps, n);
                write_subframe(&mut w, &pr, n);
            }
            _ => {
                write_subframe(&mut w, &pm, n);
                write_subframe(&mut w, &ps, n);
            }
        }
        w.align();
        let fcrc = crc16(w.out);
        w.write(u64::from(fcrc), 16);
        w.align();
        pl.recycle(&mut sc.res_pool);
        pr.recycle(&mut sc.res_pool);
        pm.recycle(&mut sc.res_pool);
        ps.recycle(&mut sc.res_pool);
    } else {
        let mut w = BitWriter::new(out);
        write_frame_header(
            &mut w,
            n,
            sample_rate,
            (channels - 1) as u8,
            bits,
            frame_index,
        );
        for ch in chans {
            let analysis = analyze_single(&ch[..n]);
            let plan = plan_subframe(&ch[..n], bits, analysis, sc);
            write_subframe(&mut w, &plan, n);
            plan.recycle(&mut sc.res_pool);
        }
        w.align();
        let fcrc = crc16(w.out);
        w.write(u64::from(fcrc), 16);
        w.align();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_scratch_res_pool_stays_bounded_and_non_empty() {
        let n = 4096;
        let mut l = Vec::with_capacity(n);
        let mut r = Vec::with_capacity(n);
        for i in 0..n {
            let s = ((i as f64 * 0.031).sin() * 2_000_000.0) as i32;
            l.push(s);
            r.push(s + ((i % 9) as i32 - 4) * 32);
        }
        let chans = [l, r];
        let mut sc = WorkerScratch::new();
        let mut out = Vec::with_capacity(32_768);
        for frame_idx in 0..120u64 {
            out.clear();
            encode_frame_planar(&chans, n, 24, 96_000, frame_idx, &mut out, &mut sc);
        }
        assert!(
            sc.res_pool.len() <= 8,
            "res_pool leaked: len={}",
            sc.res_pool.len()
        );
        assert!(
            sc.res_pool.iter().all(|v| v.capacity() > 0),
            "0-capacity Vec entered res_pool"
        );
        assert!(sc.cand_res.capacity() > 0, "cand_res lost capacity");
    }
}
