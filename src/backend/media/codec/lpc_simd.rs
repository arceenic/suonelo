use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(target_arch = "x86_64")]
use super::lpc_kernels::{
    lpc_residuals_avx2, lpc_residuals_sse41, window_autocorr_13lag_avx2,
    window_autocorr_13lag_sse41,
};
#[cfg(target_arch = "aarch64")]
use super::lpc_kernels::{lpc_residuals_neon, window_autocorr_13lag_neon};

pub(super) const MAX_LPC_ORDER: usize = 12;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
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
    pub(super) coeffs: [i32; MAX_LPC_ORDER],
}

pub(super) fn qlp_precision(block_size: usize) -> u32 {
    match block_size {
        0..=128 => 12,
        129..=256 => 13,
        257..=512 => 14,
        _ => 15,
    }
}

fn build_window_arc(kind: WindowKind, len: usize) -> Arc<[f64]> {
    if len <= 1 {
        return Arc::from(vec![1.0; len]);
    }
    let denom = (len - 1) as f64;
    let pi = std::f64::consts::PI;
    let data: Vec<f64> = match kind {
        WindowKind::Tukey50 => {
            let taper = 0.25 * denom;
            (0..len)
                .map(|i| {
                    let edge = i.min(len - 1 - i) as f64;
                    if edge >= taper {
                        1.0
                    } else {
                        0.5 * (1.0 + (pi * (1.0 - edge / taper)).cos())
                    }
                })
                .collect()
        }
        WindowKind::Hann => (0..len)
            .map(|i| 0.5 * (1.0 - (2.0 * pi * i as f64 / denom).cos()))
            .collect(),
    };
    Arc::from(data)
}

type WindowCache = OnceLock<Mutex<HashMap<(WindowKind, usize), Arc<[f64]>>>>;

pub(super) fn get_window(kind: WindowKind, len: usize) -> Arc<[f64]> {
    static TUKEY_4096: OnceLock<Arc<[f64]>> = OnceLock::new();
    static HANN_4096: OnceLock<Arc<[f64]>> = OnceLock::new();
    static TUKEY_8192: OnceLock<Arc<[f64]>> = OnceLock::new();
    static HANN_8192: OnceLock<Arc<[f64]>> = OnceLock::new();
    static OTHER_WINDOWS: WindowCache = OnceLock::new();

    match (kind, len) {
        (WindowKind::Tukey50, 4096) => {
            Arc::clone(TUKEY_4096.get_or_init(|| build_window_arc(kind, 4096)))
        }
        (WindowKind::Hann, 4096) => {
            Arc::clone(HANN_4096.get_or_init(|| build_window_arc(kind, 4096)))
        }
        (WindowKind::Tukey50, 8192) => {
            Arc::clone(TUKEY_8192.get_or_init(|| build_window_arc(kind, 8192)))
        }
        (WindowKind::Hann, 8192) => {
            Arc::clone(HANN_8192.get_or_init(|| build_window_arc(kind, 8192)))
        }
        _ => {
            let map = OTHER_WINDOWS.get_or_init(|| Mutex::new(HashMap::new()));
            let mut guard = map.lock().expect("window cache mutex poisoned");
            if let Some(existing) = guard.get(&(kind, len)) {
                return Arc::clone(existing);
            }
            if guard.len() >= 32 {
                guard.clear();
            }
            let built = build_window_arc(kind, len);
            guard.insert((kind, len), Arc::clone(&built));
            built
        }
    }
}

pub(super) fn window_and_autocorr(
    samples: &[i32],
    window: &[f64],
    max_lag: usize,
    windowed: &mut Vec<f64>,
    autoc: &mut [f64; MAX_LPC_ORDER + 1],
    kernel: SimdKernel,
) {
    let n = samples.len();
    assert!(
        window.len() >= n,
        "window length {} < sample length {}",
        window.len(),
        n
    );
    assert!(
        max_lag <= MAX_LPC_ORDER,
        "max_lag {max_lag} exceeds {MAX_LPC_ORDER}"
    );
    autoc.fill(0.0);
    if n == 0 {
        return;
    }
    windowed.clear();
    windowed.resize(n + MAX_LPC_ORDER + 4, 0.0);
    if max_lag < MAX_LPC_ORDER {
        window_autocorr_scalar(samples, window, max_lag, windowed, autoc);
        return;
    }
    match kernel {
        SimdKernel::Scalar => window_autocorr_scalar(samples, window, max_lag, windowed, autoc),
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Sse41 => {
            // SAFETY: SimdKernel::Sse41 is only constructed after CPUID confirms sse4.1;
            // `window.len() >= n`, `windowed.len() >= n + 16`, and `max_lag == MAX_LPC_ORDER`.
            unsafe { window_autocorr_13lag_sse41(samples, window, windowed, autoc) }
        }
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Avx2Fma => {
            // SAFETY: SimdKernel::Avx2Fma is only constructed after CPUID confirms avx2 + fma;
            // `window.len() >= n`, `windowed.len() >= n + 16`, and `max_lag == MAX_LPC_ORDER`.
            unsafe { window_autocorr_13lag_avx2(samples, window, windowed, autoc) }
        }
        #[cfg(target_arch = "aarch64")]
        SimdKernel::Neon => {
            // SAFETY: SimdKernel::Neon is only constructed when neon is detected;
            // `window.len() >= n`, `windowed.len() >= n + 16`, and `max_lag == MAX_LPC_ORDER`.
            unsafe { window_autocorr_13lag_neon(samples, window, windowed, autoc) }
        }
    }
}

pub(super) fn compute_lpc_residuals(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    coded_bits: u32,
    out: &mut Vec<i32>,
    kernel: SimdKernel,
) -> bool {
    let order = coeffs.len();
    if order == 0 || order > MAX_LPC_ORDER || shift >= 32 {
        out.clear();
        return false;
    }
    if samples.len() <= order {
        out.clear();
        return true;
    }
    out.resize(samples.len() - order, 0);
    let max_abs_sample = 1u64 << coded_bits.saturating_sub(1).min(30);
    let sum_abs_coeffs: u64 = coeffs.iter().map(|&c| u64::from(c.unsigned_abs())).sum();
    let fits_i32_acc = max_abs_sample
        .checked_mul(sum_abs_coeffs.saturating_add(1))
        .is_some_and(|p| p <= i32::MAX as u64);

    match kernel {
        SimdKernel::Scalar => lpc_residuals_scalar(samples, coeffs, shift, out),
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Sse41 => {
            // SAFETY: SimdKernel::Sse41 confirms sse4.1; `1 <= order <= 12`, `shift < 32`,
            // `samples.len() > order`, and `out.len() == samples.len() - order`.
            unsafe { lpc_residuals_sse41(samples, coeffs, shift, out) }
        }
        #[cfg(target_arch = "x86_64")]
        SimdKernel::Avx2Fma => {
            // SAFETY: SimdKernel::Avx2Fma confirms avx2 + fma; `1 <= order <= 12`, `shift < 32`,
            // `samples.len() > order`, `out.len() == samples.len() - order`, and `fits_i32_acc`
            // guarantees intermediate and final values remain within `[-i32::MAX, i32::MAX]`.
            unsafe { lpc_residuals_avx2(samples, coeffs, shift, fits_i32_acc, out) }
        }
        #[cfg(target_arch = "aarch64")]
        SimdKernel::Neon => {
            // SAFETY: SimdKernel::Neon confirms neon; `1 <= order <= 12`, `shift < 32`,
            // `samples.len() > order`, and `out.len() == samples.len() - order`.
            unsafe { lpc_residuals_neon(samples, coeffs, shift, out) }
        }
    }
}

pub(super) fn select_lpc_candidates(
    samples: &[i32],
    window: &[f64],
    max_order: usize,
    coded_bits: u32,
    windowed: &mut Vec<f64>,
    out: &mut Vec<LpcCandidate>,
    kernel: SimdKernel,
) {
    let n = samples.len();
    let max_order = max_order.min(MAX_LPC_ORDER).min(n.saturating_sub(1));
    if max_order == 0 {
        return;
    }
    let mut autoc = [0.0f64; MAX_LPC_ORDER + 1];
    window_and_autocorr(samples, window, max_order, windowed, &mut autoc, kernel);
    if autoc[0] <= 0.0 || !autoc[0].is_finite() {
        return;
    }
    let mut coeffs = [[0.0f64; MAX_LPC_ORDER]; MAX_LPC_ORDER];
    let mut errors = [0.0f64; MAX_LPC_ORDER];
    let available = levinson_durbin(&autoc, max_order, &mut coeffs, &mut errors);
    if available == 0 {
        return;
    }
    let precision = qlp_precision(n);
    let mut best_score = f64::INFINITY;
    let mut best_order = 0usize;
    for order in 1..=available {
        let per_res = (0.5 * (errors[order - 1] / n as f64).max(1e-12).log2() + 1.6).max(0.0);
        let hdr = (order as u64 * u64::from(coded_bits + precision)) as f64;
        let score = (n - order) as f64 * per_res + hdr;
        if score.total_cmp(&best_score).is_lt() {
            best_score = score;
            best_order = order;
        }
    }
    if best_order == 0 {
        return;
    }
    if let Some((qcoeffs, shift)) = quantize_lpc(&coeffs[best_order - 1][..best_order], precision) {
        let dup = out.iter().any(|c| {
            c.order == best_order
                && c.shift == shift
                && c.precision == precision
                && c.coeffs[..best_order] == qcoeffs[..best_order]
        });
        if !dup {
            out.push(LpcCandidate {
                order: best_order,
                shift,
                precision,
                coeffs: qcoeffs,
            });
        }
    }
}

fn levinson_durbin(
    autoc: &[f64; MAX_LPC_ORDER + 1],
    max_order: usize,
    out_coeffs: &mut [[f64; MAX_LPC_ORDER]; MAX_LPC_ORDER],
    out_errors: &mut [f64; MAX_LPC_ORDER],
) -> usize {
    let mut error = autoc[0];
    let mut lpc = [0.0f64; MAX_LPC_ORDER];
    for m in 0..max_order {
        if error <= autoc[0] * 1e-15 || !error.is_finite() {
            return m;
        }
        let mut acc = autoc[m + 1];
        for j in 0..m {
            acc -= lpc[j] * autoc[m - j];
        }
        let r = acc / error;
        if !r.is_finite() || r.abs() >= 1.0 {
            return m;
        }
        lpc[m] = r;
        for j in 0..m / 2 {
            let held = lpc[j];
            lpc[j] = held - r * lpc[m - 1 - j];
            lpc[m - 1 - j] -= r * held;
        }
        if m % 2 == 1 {
            lpc[m / 2] -= r * lpc[m / 2];
        }
        error *= 1.0 - r * r;
        out_coeffs[m][..=m].copy_from_slice(&lpc[..=m]);
        out_errors[m] = error;
    }
    max_order
}

fn quantize_lpc(coeffs: &[f64], precision: u32) -> Option<([i32; MAX_LPC_ORDER], u32)> {
    let mut largest = 0.0f64;
    for &c in coeffs {
        if !c.is_finite() {
            return None;
        }
        largest = largest.max(c.abs());
    }
    if largest <= 0.0 {
        return None;
    }
    let exp = ((largest.to_bits() >> 52) & 0x7FF) as i64 - 1023;
    let shift = (i64::from(precision) - 2 - exp).clamp(0, 15) as u32;
    let scale = (1u64 << shift) as f64;
    let (ceiling, floor) = ((1i64 << (precision - 1)) - 1, -(1i64 << (precision - 1)));
    let (mut out, mut err, mut any) = ([0i32; MAX_LPC_ORDER], 0.0f64, false);
    for (dst, &c) in out.iter_mut().zip(coeffs.iter()) {
        let target = c * scale + err;
        let rounded = ((target + 0.5).floor() as i64).clamp(floor, ceiling);
        err = target - rounded as f64;
        *dst = rounded as i32;
        any |= rounded != 0;
    }
    any.then_some((out, shift))
}

#[inline]
pub(super) fn lpc_residual_one(
    coeffs: &[i32],
    samples: &[i32],
    i: usize,
    shift: u32,
) -> (i32, bool) {
    let mut sum = 0i64;
    for (k, &c) in coeffs.iter().enumerate() {
        sum += i64::from(c) * i64::from(samples[i - 1 - k]);
    }
    let res = i64::from(samples[i]) - (sum >> shift);
    let ok = res.unsigned_abs() <= i32::MAX as u64;
    (res as i32, ok)
}

fn window_autocorr_scalar(
    samples: &[i32],
    window: &[f64],
    max_lag: usize,
    windowed: &mut [f64],
    autoc: &mut [f64; MAX_LPC_ORDER + 1],
) {
    let n = samples.len();
    for (dst, (&s, &w)) in windowed[..n].iter_mut().zip(samples.iter().zip(window)) {
        *dst = f64::from(s) * w;
    }
    for (lag, slot) in autoc.iter_mut().enumerate().take(max_lag + 1) {
        *slot = windowed[..n - lag]
            .iter()
            .zip(&windowed[lag..n])
            .map(|(&a, &b)| a * b)
            .sum();
    }
}

pub(super) fn lpc_residuals_scalar(
    samples: &[i32],
    coeffs: &[i32],
    shift: u32,
    out: &mut [i32],
) -> bool {
    let order = coeffs.len();
    let mut all_ok = true;
    for i in order..samples.len() {
        let (r, ok) = lpc_residual_one(coeffs, samples, i, shift);
        all_ok &= ok;
        out[i - order] = r;
    }
    all_ok
}
