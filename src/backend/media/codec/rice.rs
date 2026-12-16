use super::bitstream::{BitWriter, write_bits_reg, write_rice_reg};
#[cfg(test)]
pub(super) use super::crc::{crc8, crc16};

const MAX_PARTITION_ORDER: u32 = 6;
const RICE4_MAX: u32 = 14;
const RICE5_MAX: u32 = 30;
const RICE_ESCAPE_ZERO: u32 = 31;

#[derive(Clone, Copy)]
pub(super) struct ResidualPlan {
    pub(super) bits: u64,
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
    if scaled == 0 {
        0
    } else {
        (64 - scaled.leading_zeros()).min(max_k)
    }
}

#[inline]
fn exact_partition_bits(slice: &[u32], sum: u64, k: u32) -> u64 {
    let count = slice.len() as u64;
    if k == 0 {
        return count + sum;
    }
    let (mut s0, mut s1, mut s2, mut s3) = (0u64, 0u64, 0u64, 0u64);
    let (chunks, rem) = slice.as_chunks::<4>();
    for c in chunks {
        s0 += u64::from(c[0] >> k);
        s1 += u64::from(c[1] >> k);
        s2 += u64::from(c[2] >> k);
        s3 += u64::from(c[3] >> k);
    }
    let mut q_sum = s0 + s1 + s2 + s3;
    for &v in rem {
        q_sum += u64::from(v >> k);
    }
    count * u64::from(k + 1) + q_sum
}

#[inline]
fn best_k_around(slice: &[u32], sum: u64, k: u32) -> (u32, u64) {
    let count = slice.len() as u64;
    if sum == 0 {
        return (0, count);
    }
    if k == 0 {
        let mut best_k = 0;
        let mut best_cost = count + sum;
        while best_k < RICE5_MAX {
            let c = exact_partition_bits(slice, sum, best_k + 1);
            if c < best_cost {
                best_cost = c;
                best_k += 1;
            } else {
                break;
            }
        }
        return (best_k, best_cost);
    }
    let k_lo = k - 1;
    let k_hi = (k + 1).min(RICE5_MAX);
    let (mut q0, mut q1, mut q2) = (0u64, 0u64, 0u64);
    let (chunks, rem) = slice.as_chunks::<4>();
    for c in chunks {
        q0 += u64::from(c[0] >> k_lo)
            + u64::from(c[1] >> k_lo)
            + u64::from(c[2] >> k_lo)
            + u64::from(c[3] >> k_lo);
        q1 += u64::from(c[0] >> k)
            + u64::from(c[1] >> k)
            + u64::from(c[2] >> k)
            + u64::from(c[3] >> k);
        q2 += u64::from(c[0] >> k_hi)
            + u64::from(c[1] >> k_hi)
            + u64::from(c[2] >> k_hi)
            + u64::from(c[3] >> k_hi);
    }
    for &v in rem {
        q0 += u64::from(v >> k_lo);
        q1 += u64::from(v >> k);
        q2 += u64::from(v >> k_hi);
    }
    let mut best_k = k;
    let mut best_cost = count * u64::from(k + 1) + q1;
    let lo_cost = count * u64::from(k_lo + 1) + q0;
    if lo_cost < best_cost {
        best_k = k_lo;
        best_cost = lo_cost;
        while best_k > 0 {
            let c = exact_partition_bits(slice, sum, best_k - 1);
            if c < best_cost {
                best_cost = c;
                best_k -= 1;
            } else {
                break;
            }
        }
        return (best_k, best_cost);
    }
    let hi_cost = count * u64::from(k_hi + 1) + q2;
    if k < RICE5_MAX && hi_cost < best_cost {
        best_k = k_hi;
        best_cost = hi_cost;
        while best_k < RICE5_MAX {
            let c = exact_partition_bits(slice, sum, best_k + 1);
            if c < best_cost {
                best_cost = c;
                best_k += 1;
            } else {
                break;
            }
        }
    }
    (best_k, best_cost)
}

#[inline]
fn sum_u32_slice(slice: &[u32]) -> u64 {
    let (mut s0, mut s1, mut s2, mut s3) = (0u64, 0u64, 0u64, 0u64);
    let (chunks, rem) = slice.as_chunks::<4>();
    for c in chunks {
        s0 += u64::from(c[0]);
        s1 += u64::from(c[1]);
        s2 += u64::from(c[2]);
        s3 += u64::from(c[3]);
    }
    let mut total = s0 + s1 + s2 + s3;
    for &v in rem {
        total += u64::from(v);
    }
    total
}

fn best_partition_order(
    block_size: usize,
    order: usize,
    max_po: u32,
    finest_sums: &[u64; 64],
) -> u32 {
    let mut level_sums = *finest_sums;
    let mut best_po = 0u32;
    let mut best_est = u64::MAX;
    for po in (0..=max_po).rev() {
        let parts = 1usize << po;
        let part_len = block_size >> po;
        let (mut est4, mut est5) = (2u64 + 4 + 4 * parts as u64, 2u64 + 4 + 5 * parts as u64);
        for (j, &s) in level_sums[..parts].iter().enumerate() {
            let count = if j == 0 { part_len - order } else { part_len } as u64;
            if s == 0 {
                let zero_cost = count.min(5);
                est4 += zero_cost;
                est5 += zero_cost;
            } else {
                let k5 = optimal_k_lzcnt(s, count, RICE5_MAX);
                let k4 = k5.min(RICE4_MAX);
                let bias4 = if k4 == 0 {
                    0
                } else {
                    (count * ((1u64 << k4) - 1)) >> (k4 + 1)
                };
                let bias5 = if k5 == 0 {
                    0
                } else {
                    (count * ((1u64 << k5) - 1)) >> (k5 + 1)
                };
                est4 += count * u64::from(k4 + 1) + (s >> k4).saturating_sub(bias4);
                est5 += count * u64::from(k5 + 1) + (s >> k5).saturating_sub(bias5);
            }
        }
        let est = est4.min(est5);
        if est <= best_est {
            best_est = est;
            best_po = po;
        }
        if po > 0 {
            for j in 0..(parts >> 1) {
                level_sums[j] = level_sums[2 * j] + level_sums[2 * j + 1];
            }
        }
    }
    best_po
}

pub(super) fn plan_residual(
    residual: &[i32],
    block_size: usize,
    order: usize,
    folded: &mut Vec<u32>,
) -> Option<ResidualPlan> {
    if residual.contains(&i32::MIN) {
        return None;
    }
    folded.resize(residual.len(), 0);
    for (dst, &r) in folded.iter_mut().zip(residual.iter()) {
        *dst = (r.wrapping_shl(1) ^ (r >> 31)) as u32;
    }
    let mut max_po = MAX_PARTITION_ORDER.min(block_size.trailing_zeros());
    while max_po > 0 && (block_size >> max_po) <= order {
        max_po -= 1;
    }
    let finest_parts = 1usize << max_po;
    let finest_len = block_size >> max_po;
    let mut finest_sums = [0u64; 64];
    for (j, slot) in finest_sums[..finest_parts].iter_mut().enumerate() {
        let start = if j == 0 { 0 } else { j * finest_len - order };
        let end = (j + 1) * finest_len - order;
        *slot = sum_u32_slice(&folded[start..end]);
    }
    let best_po = best_partition_order(block_size, order, max_po, &finest_sums);
    let parts = 1usize << best_po;
    let part_len = block_size >> best_po;
    let group = finest_parts >> best_po;
    let mut params = [0u32; 64];
    let mut total4 = 2u64 + 4 + 4 * parts as u64;
    let mut total5 = 2u64 + 4 + 5 * parts as u64;
    let mut max_k_used = 0u32;
    for (j, slot) in params[..parts].iter_mut().enumerate() {
        let start = if j == 0 { 0 } else { j * part_len - order };
        let end = (j + 1) * part_len - order;
        let slice = &folded[start..end];
        let count = slice.len() as u64;
        let part_sum: u64 = finest_sums[j * group..(j + 1) * group].iter().sum();
        if part_sum == 0 {
            if count > 5 {
                *slot = RICE_ESCAPE_ZERO;
                total4 += 5;
                total5 += 5;
            } else {
                *slot = 0;
                total4 += count;
                total5 += count;
            }
            continue;
        }
        let k0 = optimal_k_lzcnt(part_sum, count, RICE5_MAX);
        let (k, cost) = best_k_around(slice, part_sum, k0);
        *slot = k;
        max_k_used = max_k_used.max(k);
        total5 += cost;
        total4 += if k <= RICE4_MAX {
            cost
        } else {
            exact_partition_bits(slice, part_sum, RICE4_MAX)
        };
    }
    let five_bit = max_k_used > RICE4_MAX && total5 < total4;
    if !five_bit && max_k_used > RICE4_MAX {
        for slot in &mut params[..parts] {
            if *slot != RICE_ESCAPE_ZERO {
                *slot = (*slot).min(RICE4_MAX);
            }
        }
    }
    Some(ResidualPlan {
        bits: if five_bit { total5 } else { total4 },
        partition_order: best_po,
        five_bit,
        params,
    })
}

pub(super) fn write_residual(
    w: &mut BitWriter<'_>,
    residual: &[i32],
    block_size: usize,
    order: usize,
    plan: &ResidualPlan,
) {
    w.write(u64::from(plan.five_bit), 2);
    w.write(u64::from(plan.partition_order), 4);
    let pbits = if plan.five_bit { 5 } else { 4 };
    let escape_val = if plan.five_bit { 31u64 } else { 15u64 };
    let parts = 1usize << plan.partition_order;
    let part_len = block_size >> plan.partition_order;
    let mut buf = w.buf;
    let mut bits = w.bits;
    let out = &mut *w.out;
    out.reserve(residual.len() * 2 + 64);
    let mut at = 0usize;
    for (j, &k) in plan.params[..parts].iter().enumerate() {
        let count = if j == 0 { part_len - order } else { part_len };
        if k == RICE_ESCAPE_ZERO {
            write_bits_reg(out, &mut buf, &mut bits, escape_val, pbits);
            write_bits_reg(out, &mut buf, &mut bits, 0, 5);
        } else {
            write_bits_reg(out, &mut buf, &mut bits, u64::from(k), pbits);
            for &r in &residual[at..at + count] {
                let f = (r.wrapping_shl(1) ^ (r >> 31)) as u32;
                write_rice_reg(out, &mut buf, &mut bits, f, k);
            }
        }
        at += count;
    }
    w.buf = buf;
    w.bits = bits;
}
