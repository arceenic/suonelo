use rubato::{SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction};

const MAX_INPUT: usize = 512;
const SINC_LEN: usize = 256;

pub(super) fn adaptive_chunk(period: u32, input_rate: u32, output_rate: u32) -> usize {
    if period == 0 {
        return MAX_INPUT;
    }
    u64::from(period)
        .saturating_mul(u64::from(input_rate))
        .div_ceil(u64::from(output_rate))
        .clamp(1, MAX_INPUT as u64) as usize
}

pub(super) fn build_resampler(
    input_rate: u32,
    output_rate: u32,
    chunk: usize,
    channels: usize,
) -> Result<SincFixedIn<f64>, String> {
    SincFixedIn::<f64>::new(
        f64::from(output_rate) / f64::from(input_rate),
        1.0,
        SincInterpolationParameters {
            sinc_len: SINC_LEN,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: 256,
            window: WindowFunction::BlackmanHarris2,
        },
        chunk,
        channels,
    )
    .map_err(|e| e.to_string())
}

pub(super) fn compute_lookahead(input_rate: u32, output_rate: u32) -> u64 {
    // rubato 0.15 also retains the cubic interpolation neighborhood:
    // end_idx = chunk - (sinc_len + 1) - ceil(input/output). Report that
    // complete intrinsic bound, not only its nominal half-filter delay.
    let lookahead_source =
        SINC_LEN as u64 / 2 + 1 + u64::from(input_rate).div_ceil(u64::from(output_rate));
    (lookahead_source * u64::from(output_rate)).div_ceil(u64::from(input_rate))
}

pub(super) fn deinterleave_into<S: Copy>(
    src: &[S],
    dst: &mut [Vec<f64>],
    dst_off: usize,
    count: usize,
    channels: usize,
    to_f64: impl Fn(S) -> f64,
) {
    if channels == 1 {
        for (slot, &s) in dst[0][dst_off..dst_off + count].iter_mut().zip(src) {
            *slot = to_f64(s);
        }
    } else if channels == 2 {
        let (left_ch, right_ch) = dst.split_at_mut(1);
        let left = &mut left_ch[0][dst_off..dst_off + count];
        let right = &mut right_ch[0][dst_off..dst_off + count];
        for ((l, r), pair) in left
            .iter_mut()
            .zip(right.iter_mut())
            .zip(src.as_chunks::<2>().0)
        {
            *l = to_f64(pair[0]);
            *r = to_f64(pair[1]);
        }
    } else {
        for (offset, frame) in src.chunks_exact(channels).take(count).enumerate() {
            for (ch_buf, &sample) in dst.iter_mut().zip(frame) {
                ch_buf[dst_off + offset] = to_f64(sample);
            }
        }
    }
}

pub(super) fn interleave_f64_to_f32(
    src: &[Vec<f64>],
    dst: &mut [f32],
    content: usize,
    channels: usize,
) {
    if channels == 1 {
        for (out, &s) in dst[..content].iter_mut().zip(&src[0][..content]) {
            *out = s as f32;
        }
    } else if channels == 2 {
        for ((pair, &l), &r) in dst[..content * 2]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(&src[0][..content])
            .zip(&src[1][..content])
        {
            *pair = [l as f32, r as f32];
        }
    } else {
        for (frame, out) in dst[..content * channels]
            .chunks_exact_mut(channels)
            .enumerate()
        {
            for (slot, ch_buf) in out.iter_mut().zip(src) {
                *slot = ch_buf[frame] as f32;
            }
        }
    }
}
