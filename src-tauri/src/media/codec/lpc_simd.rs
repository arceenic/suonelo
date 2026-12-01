#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub(super) const MAX_LPC_ORDER: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowKind {
    Tukey50,
    Hann,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SimdKernel {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Sse41,
    #[cfg(target_arch = "x86_64")]
    Avx2Fma,
    #[cfg(target_arch = "aarch64")]
    Neon,
}

impl SimdKernel {
    pub(super) fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
                return Self::Avx2Fma;
            }
            if is_x86_feature_detected!("sse4.1") {
                return Self::Sse41;
            }
        }
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("neon") {
            return Self::Neon;
        }
        Self::Scalar
    }
}

pub(super) struct LpcCandidate {
    pub(super) order: usize,
    pub(super) shift: u32,
    pub(super) precision: u32,
    pub(super) coeffs: [i64; MAX_LPC_ORDER],
}

pub(super) fn qlp_precision(block_size: usize) -> u32 {
    match block_size {
        0..=128 => 12,
        129..=256 => 13,
        257..=512 => 14,
        _ => 15,
    }
}

pub(super) fn build_window(kind: WindowKind, len: usize) -> Vec<f64> {
    if len <= 1 {
        return vec![1.0; len];
    }
    let denom = (len - 1) as f64;
    let pi = std::f64::consts::PI;
    match kind {
        WindowKind::Tukey50 => {
            let taper = 0.25 * denom;
            (0..len).map(|i| {
                let edge = i.min(len - 1 - i) as f64;
                if edge >= taper { 1.0 } else { 0.5 * (1.0 + (pi * (1.0 - edge / taper)).cos()) }
            }).collect()
        }
        WindowKind::Hann => (0..len).map(|i| 0.5 * (1.0 - (2.0 * pi * i as f64 / denom).cos())).collect(),
    }
}

pub(super) fn window_and_autocorr(
    samples: &[i64], window: &[f64], max_lag: usize, windowed: &mut Vec<f64>,
    autoc: &mut [f64; MAX_LPC_ORDER + 1], kernel: SimdKernel,
) {
    windowed.clear();
    windowed.resize(samples.len() + 16, 0.0);
    match kernel {
        SimdKernel::Scalar => window_autocorr_scalar(samples, window, max_lag, windowed, autoc),
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Sse41 => unsafe { window_autocorr_sse41(samples, window, max_lag, windowed, autoc) },
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Avx2Fma => unsafe { window_autocorr_avx2(samples, window, max_lag, windowed, autoc) },
        #[cfg(target_arch = "aarch64")]
        SimdKernel::Neon => unsafe { window_autocorr_neon(samples, window, max_lag, windowed, autoc) },
    }
}

pub(super) fn compute_lpc_residuals(
    samples: &[i64], coeffs: &[i64], shift: u32, out: &mut Vec<i64>, kernel: SimdKernel,
) {
    out.resize(samples.len() - coeffs.len(), 0);
    match kernel {
        SimdKernel::Scalar => lpc_residuals_scalar(samples, coeffs, shift, out),
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Sse41 => unsafe { lpc_residuals_sse41(samples, coeffs, shift, out) },
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Avx2Fma => unsafe { lpc_residuals_avx2(samples, coeffs, shift, out) },
        #[cfg(target_arch = "aarch64")]
        SimdKernel::Neon => unsafe { lpc_residuals_neon(samples, coeffs, shift, out) },
    }
}

pub(super) fn select_lpc_candidates(
    samples: &[i64], window: &[f64], max_order: usize, coded_bits: u32,
    windowed: &mut Vec<f64>, out: &mut Vec<LpcCandidate>, kernel: SimdKernel,
) {
    let n = samples.len();
    let max_order = max_order.min(MAX_LPC_ORDER).min(n.saturating_sub(1));
    if max_order == 0 { return; }
    let mut autoc = [0.0f64; MAX_LPC_ORDER + 1];
    window_and_autocorr(samples, window, max_order, windowed, &mut autoc, kernel);
    if autoc[0] <= 0.0 || !autoc[0].is_finite() { return; }
    let mut coeffs = [[0.0f64; MAX_LPC_ORDER]; MAX_LPC_ORDER];
    let mut errors = [0.0f64; MAX_LPC_ORDER];
    let available = levinson_durbin(&autoc, max_order, &mut coeffs, &mut errors);
    if available == 0 { return; }
    let precision = qlp_precision(n);
    let mut ranked = [(f64::INFINITY, 0usize); MAX_LPC_ORDER];
    for order in 1..=available {
        let per_res = (0.5 * (errors[order - 1] / n as f64).max(1e-12).log2() + 1.6).max(0.0);
        let hdr = (order as u64 * u64::from(coded_bits + precision)) as f64;
        ranked[order - 1] = ((n - order) as f64 * per_res + hdr, order);
    }
    ranked[..available].sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    for &(_, order) in ranked[..available].iter().take(1) {
        if let Some((qcoeffs, shift)) = quantize_lpc(&coeffs[order - 1][..order], precision) {
            out.push(LpcCandidate { order, shift, precision, coeffs: qcoeffs });
        }
    }
}

fn levinson_durbin(
    autoc: &[f64; MAX_LPC_ORDER + 1], max_order: usize,
    out_coeffs: &mut [[f64; MAX_LPC_ORDER]; MAX_LPC_ORDER], out_errors: &mut [f64; MAX_LPC_ORDER],
) -> usize {
    let mut error = autoc[0];
    let mut lpc = [0.0f64; MAX_LPC_ORDER];
    for m in 0..max_order {
        if error <= autoc[0] * 1e-15 || !error.is_finite() { return m; }
        let mut acc = autoc[m + 1];
        for j in 0..m { acc -= lpc[j] * autoc[m - j]; }
        let r = acc / error;
        if !r.is_finite() || r.abs() >= 1.0 { return m; }
        lpc[m] = r;
        for j in 0..m / 2 {
            let held = lpc[j];
            lpc[j] = held - r * lpc[m - 1 - j];
            lpc[m - 1 - j] -= r * held;
        }
        if m % 2 == 1 { lpc[m / 2] -= r * lpc[m / 2]; }
        error *= 1.0 - r * r;
        out_coeffs[m][..=m].copy_from_slice(&lpc[..=m]);
        out_errors[m] = error;
    }
    max_order
}

fn quantize_lpc(coeffs: &[f64], precision: u32) -> Option<([i64; MAX_LPC_ORDER], u32)> {
    let mut largest = 0.0f64;
    for &c in coeffs {
        if !c.is_finite() { return None; }
        largest = largest.max(c.abs());
    }
    if largest <= 0.0 { return None; }
    let exp = ((largest.to_bits() >> 52) & 0x7FF) as i64 - 1023;
    let shift = (i64::from(precision) - 2 - exp).clamp(0, 15) as u32;
    let scale = (1u64 << shift) as f64;
    let (ceiling, floor) = ((1i64 << (precision - 1)) - 1, -(1i64 << (precision - 1)));
    let (mut out, mut err, mut any) = ([0i64; MAX_LPC_ORDER], 0.0f64, false);
    for (dst, &c) in out.iter_mut().zip(coeffs.iter()) {
        let target = c * scale + err;
        let rounded = ((target + 0.5).floor() as i64).clamp(floor, ceiling);
        err = target - rounded as f64;
        *dst = rounded;
        any |= rounded != 0;
    }
    any.then_some((out, shift))
}

#[inline]
fn lpc_predict_one(coeffs: &[i64], prior: &[i64], shift: u32) -> i64 {
    let at = prior.len();
    let sum = coeffs.iter().enumerate().fold(0i64, |s, (k, &c)| s.wrapping_add(c.wrapping_mul(prior[at - 1 - k])));
    sum >> shift
}

fn window_autocorr_scalar(
    samples: &[i64], window: &[f64], max_lag: usize, windowed: &mut [f64], autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    for i in 0..n { windowed[i] = samples[i] as f64 * window[i]; }
    for (lag, slot) in autoc.iter_mut().enumerate().take(max_lag + 1) {
        *slot = windowed[..n - lag].iter().zip(&windowed[lag..n]).map(|(&a, &b)| a * b).sum();
    }
}

fn lpc_residuals_scalar(samples: &[i64], coeffs: &[i64], shift: u32, out: &mut [i64]) {
    let order = coeffs.len();
    for i in order..samples.len() {
        out[i - order] = samples[i].wrapping_sub(lpc_predict_one(coeffs, &samples[..i], shift));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn hsum_pd256(v: __m256d) -> f64 {
    let s2 = _mm_add_pd(_mm256_castpd256_pd128(v), _mm256_extractf128_pd(v, 1));
    _mm_cvtsd_f64(_mm_hadd_pd(s2, s2))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn window_autocorr_avx2(
    samples: &[i64], window: &[f64], max_lag: usize, windowed: &mut [f64], autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    unsafe {
        let mut i = 0;
        while i + 4 <= n {
            let iv = _mm_set_epi32(samples[i + 3] as i32, samples[i + 2] as i32, samples[i + 1] as i32, samples[i] as i32);
            _mm256_storeu_pd(windowed.as_mut_ptr().add(i), _mm256_mul_pd(_mm256_cvtepi32_pd(iv), _mm256_loadu_pd(window.as_ptr().add(i))));
            i += 4;
        }
        while i < n { windowed[i] = samples[i] as f64 * window[i]; i += 1; }
        let (ptr, zero, mut lag) = (windowed.as_ptr(), _mm256_setzero_pd(), 0);
        while lag + 4 <= max_lag + 1 {
            let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
            for j in (0..n).step_by(4) {
                let x = _mm256_loadu_pd(ptr.add(j));
                a0 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + lag)), a0);
                a1 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + lag + 1)), a1);
                a2 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + lag + 2)), a2);
                a3 = _mm256_fmadd_pd(x, _mm256_loadu_pd(ptr.add(j + lag + 3)), a3);
            }
            (autoc[lag], autoc[lag + 1], autoc[lag + 2], autoc[lag + 3]) = (hsum_pd256(a0), hsum_pd256(a1), hsum_pd256(a2), hsum_pd256(a3));
            lag += 4;
        }
        while lag <= max_lag {
            let mut a0 = zero;
            for j in (0..n).step_by(4) { a0 = _mm256_fmadd_pd(_mm256_loadu_pd(ptr.add(j)), _mm256_loadu_pd(ptr.add(j + lag)), a0); }
            autoc[lag] = hsum_pd256(a0);
            lag += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn lpc_residuals_avx2(samples: &[i64], coeffs: &[i64], shift: u32, out: &mut [i64]) {
    let (order, n) = (coeffs.len(), samples.len());
    unsafe {
        let (s_ptr, out_ptr, shift_v, mut i) = (samples.as_ptr(), out.as_mut_ptr(), _mm_cvtsi64_si128(i64::from(shift)), order);
        while i + 4 <= n {
            let mut acc = _mm256_setzero_si256();
            for (step, &coeff) in coeffs.iter().enumerate() {
                acc = _mm256_add_epi64(acc, _mm256_mul_epi32(_mm256_loadu_si256(s_ptr.add(i - 1 - step).cast()), _mm256_set1_epi64x(coeff)));
            }
            let sign = _mm256_shuffle_epi32(_mm256_srai_epi32(acc, 31), 0xF5);
            let pred = _mm256_xor_si256(_mm256_srl_epi64(_mm256_xor_si256(acc, sign), shift_v), sign);
            _mm256_storeu_si256(out_ptr.add(i - order).cast(), _mm256_sub_epi64(_mm256_loadu_si256(s_ptr.add(i).cast()), pred));
            i += 4;
        }
        while i < n { out[i - order] = samples[i].wrapping_sub(lpc_predict_one(coeffs, &samples[..i], shift)); i += 1; }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn window_autocorr_sse41(
    samples: &[i64], window: &[f64], max_lag: usize, windowed: &mut [f64], autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    unsafe {
        let mut i = 0;
        while i + 2 <= n {
            let iv = _mm_set_epi32(0, 0, samples[i + 1] as i32, samples[i] as i32);
            _mm_storeu_pd(windowed.as_mut_ptr().add(i), _mm_mul_pd(_mm_cvtepi32_pd(iv), _mm_loadu_pd(window.as_ptr().add(i))));
            i += 2;
        }
        while i < n { windowed[i] = samples[i] as f64 * window[i]; i += 1; }
        let ptr = windowed.as_ptr();
        for (lag, slot) in autoc.iter_mut().enumerate().take(max_lag + 1) {
            let mut acc = _mm_setzero_pd();
            for j in (0..n).step_by(2) { acc = _mm_add_pd(acc, _mm_mul_pd(_mm_loadu_pd(ptr.add(j)), _mm_loadu_pd(ptr.add(j + lag)))); }
            *slot = _mm_cvtsd_f64(_mm_hadd_pd(acc, acc));
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn lpc_residuals_sse41(samples: &[i64], coeffs: &[i64], shift: u32, out: &mut [i64]) {
    let (order, n) = (coeffs.len(), samples.len());
    unsafe {
        let (s_ptr, out_ptr, shift_v, mut i) = (samples.as_ptr(), out.as_mut_ptr(), _mm_cvtsi64_si128(i64::from(shift)), order);
        while i + 2 <= n {
            let mut acc = _mm_setzero_si128();
            for (step, &coeff) in coeffs.iter().enumerate() {
                acc = _mm_add_epi64(acc, _mm_mul_epi32(_mm_loadu_si128(s_ptr.add(i - 1 - step).cast()), _mm_set1_epi64x(coeff)));
            }
            let sign = _mm_shuffle_epi32(_mm_srai_epi32(acc, 31), 0xF5);
            let pred = _mm_xor_si128(_mm_srl_epi64(_mm_xor_si128(acc, sign), shift_v), sign);
            _mm_storeu_si128(out_ptr.add(i - order).cast(), _mm_sub_epi64(_mm_loadu_si128(s_ptr.add(i).cast()), pred));
            i += 2;
        }
        while i < n { out[i - order] = samples[i].wrapping_sub(lpc_predict_one(coeffs, &samples[..i], shift)); i += 1; }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn window_autocorr_neon(
    samples: &[i64], window: &[f64], max_lag: usize, windowed: &mut [f64], autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    unsafe {
        let mut i = 0;
        while i + 2 <= n {
            vst1q_f64(windowed.as_mut_ptr().add(i), vmulq_f64(vcvtq_f64_s64(vld1q_s64(samples.as_ptr().add(i))), vld1q_f64(window.as_ptr().add(i))));
            i += 2;
        }
        while i < n { windowed[i] = samples[i] as f64 * window[i]; i += 1; }
        let ptr = windowed.as_ptr();
        for (lag, slot) in autoc.iter_mut().enumerate().take(max_lag + 1) {
            let mut acc = vdupq_n_f64(0.0);
            for j in (0..n).step_by(2) { acc = vfmaq_f64(acc, vld1q_f64(ptr.add(j)), vld1q_f64(ptr.add(j + lag))); }
            *slot = vaddvq_f64(acc);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn lpc_residuals_neon(samples: &[i64], coeffs: &[i64], shift: u32, out: &mut [i64]) {
    let (order, n) = (coeffs.len(), samples.len());
    unsafe {
        let (s_ptr, out_ptr, shift_v, mut i) = (samples.as_ptr(), out.as_mut_ptr(), vdupq_n_s64(-(i64::from(shift))), order);
        while i + 2 <= n {
            let mut acc = vdupq_n_s64(0);
            for (step, &coeff) in coeffs.iter().enumerate() {
                acc = vaddq_s64(acc, vmull_s32(vmovn_s64(vld1q_s64(s_ptr.add(i - 1 - step))), vdup_n_s32(coeff as i32)));
            }
            vst1q_s64(out_ptr.add(i - order), vsubq_s64(vld1q_s64(s_ptr.add(i)), vshlq_s64(acc, shift_v)));
            i += 2;
        }
        while i < n { out[i - order] = samples[i].wrapping_sub(lpc_predict_one(coeffs, &samples[..i], shift)); i += 1; }
    }
}
