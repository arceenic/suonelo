#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

use super::lpc_simd::{MAX_LPC_ORDER, lpc_residual_one, lpc_residuals_scalar};

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must ensure CPU supports `avx2`.
unsafe fn hsum_pd256(v: __m256d) -> f64 {
    let s2 = _mm_add_pd(_mm256_castpd256_pd128(v), _mm256_extractf128_pd(v, 1));
    _mm_cvtsd_f64(_mm_hadd_pd(s2, s2))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
/// # Safety
/// Caller must ensure CPU supports `avx2` and `fma`, `window.len() >= samples.len()`,
/// and `windowed.len() >= samples.len() + MAX_LPC_ORDER + 4`.
pub(super) unsafe fn window_autocorr_13lag_avx2(
    samples: &[i32],
    window: &[f64],
    windowed: &mut [f64],
    autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    // SAFETY: Caller verified `window.len() >= n` and `windowed.len() >= n + 16`.
    // Every `ptr.add(j + lag)` reads 4 doubles ending at `j + lag + 3 <= (n - 1) + 12 + 3 = n + 14 < n + 16`.
    unsafe {
        let s_ptr = samples.as_ptr();
        let w_ptr = window.as_ptr();
        let out_ptr = windowed.as_mut_ptr();
        let mut i = 0;
        while i + 8 <= n {
            let v0 = _mm256_mul_pd(
                _mm256_cvtepi32_pd(_mm_loadu_si128(s_ptr.add(i).cast())),
                _mm256_loadu_pd(w_ptr.add(i)),
            );
            let v1 = _mm256_mul_pd(
                _mm256_cvtepi32_pd(_mm_loadu_si128(s_ptr.add(i + 4).cast())),
                _mm256_loadu_pd(w_ptr.add(i + 4)),
            );
            _mm256_storeu_pd(out_ptr.add(i), v0);
            _mm256_storeu_pd(out_ptr.add(i + 4), v1);
            i += 8;
        }
        while i < n {
            *out_ptr.add(i) = f64::from(*s_ptr.add(i)) * *w_ptr.add(i);
            i += 1;
        }
        let ptr = windowed.as_ptr();
        let zero = _mm256_setzero_pd();
        let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
        let (mut a4, mut a5, mut a6, mut a7) = (zero, zero, zero, zero);
        let (mut a8, mut a9, mut a10, mut a11) = (zero, zero, zero, zero);
        let mut a12 = zero;
        let mut j = 0usize;
        while j < n {
            let x = _mm256_loadu_pd(ptr.add(j));
            a0 = _mm256_fmadd_pd(x, x, a0);
            a1 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 1)), a1);
            a2 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 2)), a2);
            a3 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 3)), a3);
            a4 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 4)), a4);
            a5 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 5)), a5);
            a6 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 6)), a6);
            a7 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 7)), a7);
            a8 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 8)), a8);
            a9 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 9)), a9);
            a10 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 10)), a10);
            a11 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 11)), a11);
            a12 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + 12)), a12);
            j += 4;
        }
        let accs = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12];
        for (slot, v) in autoc.iter_mut().zip(accs) {
            *slot = hsum_pd256(v);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must ensure CPU supports `avx2`, `1 <= ORDER <= 12`, `coeffs.len() >= ORDER`,
/// `samples.len() > ORDER`, `out.len() == samples.len() - ORDER`, `shift < 32`, and that
/// the caller verified intermediate accumulators and residuals cannot overflow `i32`.
unsafe fn lpc_residuals_avx2_32<const ORDER: usize>(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    out: &mut [i32],
) -> bool {
    let n = samples.len();
    // SAFETY: Bounds `i >= ORDER`, `i + 8 <= n`, `k < ORDER` keep all loads in `[0..n)` and
    // stores in `[0..n - ORDER)`.
    unsafe {
        let mut hoisted = [_mm256_setzero_si256(); ORDER];
        for (slot, &coeff) in hoisted.iter_mut().zip(&coeffs[..ORDER]) {
            *slot = _mm256_set1_epi32(coeff);
        }
        let s_ptr = samples.as_ptr();
        let out_ptr = out.as_mut_ptr();
        let shift_v = _mm_cvtsi32_si128(shift as i32);
        let mut i = ORDER;
        while i + 8 <= n {
            let mut acc = _mm256_setzero_si256();
            for (k, &coeff_v) in hoisted.iter().enumerate() {
                let s = _mm256_loadu_si256(s_ptr.add(i - 1 - k).cast());
                acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(s, coeff_v));
            }
            let pred = _mm256_sra_epi32(acc, shift_v);
            let cur = _mm256_loadu_si256(s_ptr.add(i).cast());
            _mm256_storeu_si256(out_ptr.add(i - ORDER).cast(), _mm256_sub_epi32(cur, pred));
            i += 8;
        }
        let mut ok = true;
        while i < n {
            let (r, step_ok) = lpc_residual_one(&coeffs[..ORDER], samples, i, shift);
            ok &= step_ok;
            out[i - ORDER] = r;
            i += 1;
        }
        ok
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must ensure CPU supports `avx2`, `1 <= ORDER <= 12`, `coeffs.len() >= ORDER`,
/// `samples.len() > ORDER`, `out.len() == samples.len() - ORDER`, and `shift < 32`.
unsafe fn lpc_residuals_avx2_64<const ORDER: usize>(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    out: &mut [i32],
) -> bool {
    let n = samples.len();
    // SAFETY: Bounds `i >= ORDER`, `i + 4 <= n`, `k < ORDER` keep all loads in `[0..n)` and
    // stores in `[0..n - ORDER)`.
    unsafe {
        let mut hoisted = [_mm256_setzero_si256(); ORDER];
        for (slot, &coeff) in hoisted.iter_mut().zip(&coeffs[..ORDER]) {
            *slot = _mm256_set1_epi64x(i64::from(coeff));
        }
        let s_ptr = samples.as_ptr();
        let out_ptr = out.as_mut_ptr();
        let shift_v = _mm_cvtsi64_si128(i64::from(shift));
        let max_v = _mm256_set1_epi64x(i64::from(i32::MAX));
        let min_v = _mm256_set1_epi64x(-i64::from(i32::MAX));
        let mut overflow = _mm256_setzero_si256();
        let mut i = ORDER;
        while i + 4 <= n {
            let mut acc = _mm256_setzero_si256();
            for (k, &coeff_v) in hoisted.iter().enumerate() {
                let s = _mm256_cvtepi32_epi64(_mm_loadu_si128(s_ptr.add(i - 1 - k).cast()));
                acc = _mm256_add_epi64(acc, _mm256_mul_epi32(s, coeff_v));
            }
            let sign = _mm256_shuffle_epi32(_mm256_srai_epi32(acc, 31), 0xF5);
            let pred =
                _mm256_xor_si256(_mm256_srl_epi64(_mm256_xor_si256(acc, sign), shift_v), sign);
            let cur = _mm256_cvtepi32_epi64(_mm_loadu_si128(s_ptr.add(i).cast()));
            let res = _mm256_sub_epi64(cur, pred);
            let bad = _mm256_or_si256(
                _mm256_cmpgt_epi64(res, max_v),
                _mm256_cmpgt_epi64(min_v, res),
            );
            overflow = _mm256_or_si256(overflow, bad);
            let lo = _mm256_shuffle_epi32(res, 0x08);
            let packed = _mm256_castsi256_si128(_mm256_permute4x64_epi64(lo, 0xD8));
            _mm_storeu_si128(out_ptr.add(i - ORDER).cast(), packed);
            i += 4;
        }
        let mut ok = _mm256_testz_si256(overflow, overflow) != 0;
        while i < n {
            let (r, step_ok) = lpc_residual_one(&coeffs[..ORDER], samples, i, shift);
            ok &= step_ok;
            out[i - ORDER] = r;
            i += 1;
        }
        ok
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must ensure CPU supports `avx2`, `1 <= coeffs.len() <= 12`, `samples.len() > coeffs.len()`,
/// `out.len() == samples.len() - coeffs.len()`, `shift < 32`, and `fits_i32_acc` holds when true.
pub(super) unsafe fn lpc_residuals_avx2(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    fits_i32_acc: bool,
    out: &mut [i32],
) -> bool {
    macro_rules! dispatch {
        ($($ord:literal),+) => {
            match (fits_i32_acc, coeffs.len()) {
                // SAFETY: `coeffs.len() == $ord` and caller guaranteed preconditions.
                $((true, $ord) => unsafe { lpc_residuals_avx2_32::<$ord>(samples, coeffs, shift, out) },)+
                // SAFETY: `coeffs.len() == $ord` and caller guaranteed preconditions.
                $((false, $ord) => unsafe { lpc_residuals_avx2_64::<$ord>(samples, coeffs, shift, out) },)+
                _ => lpc_residuals_scalar(samples, coeffs, shift, out),
            }
        };
    }
    dispatch!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
/// # Safety
/// Caller must ensure CPU supports `sse4.1`, `window.len() >= samples.len()`,
/// and `windowed.len() >= samples.len() + MAX_LPC_ORDER + 4`.
pub(super) unsafe fn window_autocorr_13lag_sse41(
    samples: &[i32],
    window: &[f64],
    windowed: &mut [f64],
    autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    // SAFETY: Caller verified `window.len() >= n` and `windowed.len() >= n + 16`.
    unsafe {
        let mut i = 0;
        while i + 2 <= n {
            let iv = _mm_set_epi32(0, 0, samples[i + 1], samples[i]);
            _mm_storeu_pd(
                windowed.as_mut_ptr().add(i),
                _mm_mul_pd(_mm_cvtepi32_pd(iv), _mm_loadu_pd(window.as_ptr().add(i))),
            );
            i += 2;
        }
        while i < n {
            windowed[i] = f64::from(samples[i]) * window[i];
            i += 1;
        }
        let ptr = windowed.as_ptr();
        for (lag, slot) in autoc.iter_mut().enumerate() {
            let mut acc = _mm_setzero_pd();
            for j in (0..n).step_by(2) {
                acc = _mm_add_pd(
                    acc,
                    _mm_mul_pd(_mm_loadu_pd(ptr.add(j)), _mm_loadu_pd(ptr.add(j + lag))),
                );
            }
            *slot = _mm_cvtsd_f64(_mm_hadd_pd(acc, acc));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
/// # Safety
/// Caller must ensure CPU supports `sse4.1`, `1 <= coeffs.len() <= 12`,
/// `samples.len() > coeffs.len()`, `out.len() == samples.len() - coeffs.len()`, and `shift < 32`.
pub(super) unsafe fn lpc_residuals_sse41(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    out: &mut [i32],
) -> bool {
    let (order, n) = (coeffs.len(), samples.len());
    // SAFETY: Bounds `i >= order`, `i + 2 <= n`, `step < order` keep all 8-byte loads within `samples`.
    unsafe {
        let s_ptr = samples.as_ptr();
        let out_ptr = out.as_mut_ptr();
        let shift_v = _mm_cvtsi64_si128(i64::from(shift));
        let max_v = _mm_set1_epi64x(i64::from(i32::MAX));
        let min_v = _mm_set1_epi64x(-i64::from(i32::MAX));
        let mut overflow = _mm_setzero_si128();
        let mut i = order;
        while i + 2 <= n {
            let mut acc = _mm_setzero_si128();
            for (step, &coeff) in coeffs.iter().enumerate() {
                let s = _mm_cvtepi32_epi64(_mm_loadl_epi64(s_ptr.add(i - 1 - step).cast()));
                acc = _mm_add_epi64(acc, _mm_mul_epi32(s, _mm_set1_epi64x(i64::from(coeff))));
            }
            let sign = _mm_shuffle_epi32(_mm_srai_epi32(acc, 31), 0xF5);
            let pred = _mm_xor_si128(_mm_srl_epi64(_mm_xor_si128(acc, sign), shift_v), sign);
            let cur = _mm_cvtepi32_epi64(_mm_loadl_epi64(s_ptr.add(i).cast()));
            let res = _mm_sub_epi64(cur, pred);
            let bad = _mm_or_si128(_mm_cmpgt_epi64(res, max_v), _mm_cmpgt_epi64(min_v, res));
            overflow = _mm_or_si128(overflow, bad);
            _mm_storel_epi64(out_ptr.add(i - order).cast(), _mm_shuffle_epi32(res, 0x08));
            i += 2;
        }
        let mut ok = _mm_test_all_zeros(overflow, overflow) != 0;
        while i < n {
            let (r, step_ok) = lpc_residual_one(coeffs, samples, i, shift);
            ok &= step_ok;
            out[i - order] = r;
            i += 1;
        }
        ok
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
/// # Safety
/// Caller must ensure CPU supports `neon`, `window.len() >= samples.len()`,
/// and `windowed.len() >= samples.len() + MAX_LPC_ORDER + 4`.
pub(super) unsafe fn window_autocorr_13lag_neon(
    samples: &[i32],
    window: &[f64],
    windowed: &mut [f64],
    autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    // SAFETY: Caller verified `window.len() >= n` and `windowed.len() >= n + 16`.
    unsafe {
        let mut i = 0;
        while i + 2 <= n {
            let s = vcvtq_f64_s64(vmovl_s32(vld1_s32(samples.as_ptr().add(i))));
            vst1q_f64(
                windowed.as_mut_ptr().add(i),
                vmulq_f64(s, vld1q_f64(window.as_ptr().add(i))),
            );
            i += 2;
        }
        while i < n {
            windowed[i] = f64::from(samples[i]) * window[i];
            i += 1;
        }
        let ptr = windowed.as_ptr();
        let z = vdupq_n_f64(0.0);
        let (mut a0, mut a1, mut a2, mut a3) = (z, z, z, z);
        let (mut a4, mut a5, mut a6, mut a7) = (z, z, z, z);
        let (mut a8, mut a9, mut a10, mut a11) = (z, z, z, z);
        let mut a12 = z;
        for j in (0..n).step_by(2) {
            let x = vld1q_f64(ptr.add(j));
            a0 = vfmaq_f64(a0, x, x);
            a1 = vfmaq_f64(a1, x, vld1q_f64(ptr.add(j + 1)));
            a2 = vfmaq_f64(a2, x, vld1q_f64(ptr.add(j + 2)));
            a3 = vfmaq_f64(a3, x, vld1q_f64(ptr.add(j + 3)));
            a4 = vfmaq_f64(a4, x, vld1q_f64(ptr.add(j + 4)));
            a5 = vfmaq_f64(a5, x, vld1q_f64(ptr.add(j + 5)));
            a6 = vfmaq_f64(a6, x, vld1q_f64(ptr.add(j + 6)));
            a7 = vfmaq_f64(a7, x, vld1q_f64(ptr.add(j + 7)));
            a8 = vfmaq_f64(a8, x, vld1q_f64(ptr.add(j + 8)));
            a9 = vfmaq_f64(a9, x, vld1q_f64(ptr.add(j + 9)));
            a10 = vfmaq_f64(a10, x, vld1q_f64(ptr.add(j + 10)));
            a11 = vfmaq_f64(a11, x, vld1q_f64(ptr.add(j + 11)));
            a12 = vfmaq_f64(a12, x, vld1q_f64(ptr.add(j + 12)));
        }
        let accs = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12];
        for (slot, v) in autoc.iter_mut().zip(accs) {
            *slot = vaddvq_f64(v);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
/// # Safety
/// Caller must ensure CPU supports `neon`, `1 <= coeffs.len() <= 12`,
/// `samples.len() > coeffs.len()`, `out.len() == samples.len() - coeffs.len()`, and `shift < 32`.
pub(super) unsafe fn lpc_residuals_neon(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    out: &mut [i32],
) -> bool {
    let (order, n) = (coeffs.len(), samples.len());
    // SAFETY: Bounds `i >= order`, `i + 2 <= n`, `step < order` keep all 8-byte loads within `samples`.
    unsafe {
        let s_ptr = samples.as_ptr();
        let out_ptr = out.as_mut_ptr();
        let shift_v = vdupq_n_s64(-(i64::from(shift)));
        let max_v = vdupq_n_s64(i64::from(i32::MAX));
        let min_v = vdupq_n_s64(-i64::from(i32::MAX));
        let mut overflow = vdupq_n_u64(0);
        let mut i = order;
        while i + 2 <= n {
            let mut acc = vdupq_n_s64(0);
            for (step, &coeff) in coeffs.iter().enumerate() {
                acc = vaddq_s64(
                    acc,
                    vmull_s32(vld1_s32(s_ptr.add(i - 1 - step)), vdup_n_s32(coeff)),
                );
            }
            let pred = vshlq_s64(acc, shift_v);
            let cur = vmovl_s32(vld1_s32(s_ptr.add(i)));
            let res = vsubq_s64(cur, pred);
            overflow = vorrq_u64(
                overflow,
                vorrq_u64(vcgtq_s64(res, max_v), vcltq_s64(res, min_v)),
            );
            vst1_s32(out_ptr.add(i - order), vmovn_s64(res));
            i += 2;
        }
        let mut ok = (vgetq_lane_u64::<0>(overflow) | vgetq_lane_u64::<1>(overflow)) == 0;
        while i < n {
            let (r, step_ok) = lpc_residual_one(coeffs, samples, i, shift);
            ok &= step_ok;
            out[i - order] = r;
            i += 1;
        }
        ok
    }
}
