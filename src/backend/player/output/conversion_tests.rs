use super::ConvertedSink;
use crate::player::output::PcmTarget;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, AudioSink, SinkMeasurement, load_volume};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Capture {
    samples: Vec<f32>,
    gain: Vec<f32>,
    limit: usize,
    submitted: u64,
    drains: usize,
    period: u32,
}
struct Recorder {
    state: Arc<Mutex<Capture>>,
    channels: usize,
}
impl AudioSink for Recorder {
    fn measurement(&self) -> SinkMeasurement {
        let state = self.state.lock().unwrap();
        SinkMeasurement {
            submitted_frames: state.submitted,
            downstream_queue_frames: Some(0),
            period_frames: state.period,
            ..SinkMeasurement::default()
        }
    }
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        gain: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(0);
        }
        let AudioFrames::F32 { samples } = frames else {
            panic!("converter output must be processed");
        };
        let mut state = self.state.lock().unwrap();
        let count = frames.frame_count(self.channels).min(state.limit);
        state
            .samples
            .extend_from_slice(&samples[..count * self.channels]);
        state.gain.push(load_volume(gain));
        state.submitted += count as u64;
        Ok(count)
    }
    fn pause(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        state.samples.clear();
        state.submitted = 0;
        Ok(())
    }
    fn drain(&mut self, _: &AtomicBool) -> Result<(), String> {
        self.state.lock().unwrap().drains += 1;
        Ok(())
    }
}

fn setup(
    input: u32,
    output: u32,
    channels: usize,
    limit: usize,
) -> (Box<dyn AudioSink>, Arc<Mutex<Capture>>, Arc<AtomicU32>) {
    setup_period(input, output, channels, limit, 0)
}

fn setup_period(
    input: u32,
    output: u32,
    channels: usize,
    limit: usize,
    period: u32,
) -> (Box<dyn AudioSink>, Arc<Mutex<Capture>>, Arc<AtomicU32>) {
    let state = Arc::new(Mutex::new(Capture {
        limit,
        period,
        ..Capture::default()
    }));
    let recorder = Recorder {
        state: state.clone(),
        channels,
    };
    let mut sink = ConvertedSink::wrap(Box::new(recorder), input, output, channels as u16).unwrap();
    let gain = Arc::new(AtomicU32::new(0.25_f32.to_bits()));
    sink.attach_gain(gain.clone());
    (sink, state, gain)
}

#[test]
fn tiny_native_periods_bound_transfer_blocks_and_report_intrinsic_lookahead_once() {
    let cancel = AtomicBool::new(false);
    for (input_rate, output_rate, period) in [
        (44_100_u32, 192_000_u32, 32_u32),
        (44_100, 384_000, 8),
        (192_000, 44_100, 16),
        (48_000, 44_100, 480),
    ] {
        let (mut sink, state, gain) = setup_period(input_rate, output_rate, 1, usize::MAX, period);
        let quantum = u64::from(output_rate).div_ceil(u64::from(input_rate));
        let initial = sink.measurement();
        assert!(u64::from(initial.converter_block_frames) <= u64::from(period) + quantum);
        assert_eq!(
            initial.converter_lookahead_frames,
            ((128 + 1 + u64::from(input_rate).div_ceil(u64::from(output_rate)))
                * u64::from(output_rate))
            .div_ceil(u64::from(input_rate))
        );
        let mut queued_max = 0;
        for index in 0..2048 {
            sink.write(
                AudioFrames::F32 {
                    samples: &[if index == 800 { 1.0 } else { 0.0 }],
                },
                &gain,
                &cancel,
            )
            .unwrap();
            let measurement = sink.measurement();
            let queued = measurement.downstream_queue_frames.unwrap();
            queued_max = queued_max.max(queued);
            assert_eq!(
                measurement.converter_delay_frames, 0,
                "lookahead is already in queued frames"
            );
            assert!(
                queued
                    <= measurement.converter_lookahead_frames
                        + u64::from(measurement.converter_block_frames)
                        + quantum
                        + 4,
                "{input_rate}->{output_rate}/{period}: queued {queued}, lookahead {}, block {}",
                measurement.converter_lookahead_frames,
                measurement.converter_block_frames
            );
        }
        drain(sink.as_mut(), &cancel);
        let state = state.lock().unwrap();
        assert_eq!(
            state.samples.len(),
            2048 * output_rate as usize / input_rate as usize
        );
        let peak = state
            .samples
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0;
        assert!(
            peak.abs_diff(800 * output_rate as usize / input_rate as usize) <= quantum as usize + 1
        );
        eprintln!(
            "adaptive {input_rate}->{output_rate}, native period {period}, block {}, intrinsic lookahead {}, measured wrapper queue max {queued_max}",
            initial.converter_block_frames, initial.converter_lookahead_frames
        );
    }
}

fn feed(
    sink: &mut dyn AudioSink,
    samples: &[f32],
    channels: usize,
    gain: &AtomicU32,
    cancel: &AtomicBool,
) {
    let mut offset = 0;
    while offset < samples.len() {
        let count = sink
            .write(
                AudioFrames::F32 {
                    samples: &samples[offset..],
                },
                gain,
                cancel,
            )
            .unwrap();
        offset += count * channels;
    }
}

fn drain(sink: &mut dyn AudioSink, cancel: &AtomicBool) {
    sink.drain(cancel).unwrap();
    assert_eq!(sink.measurement().downstream_queue_frames, Some(0));
}

#[test]
fn single_drain_call_completes_all_buffered_and_tail_samples_under_partial_writes() {
    let cancel = AtomicBool::new(false);
    let (mut sink, state, gain) = setup(44_100, 48_000, 2, 7);
    let length = 777;
    let samples: Vec<_> = (0..length)
        .flat_map(|n| [n as f32 / 2048.0, -(n as f32) / 4096.0])
        .collect();
    feed(sink.as_mut(), &samples, 2, &gain, &cancel);
    // Single drain call (matching OutputOwner::drain) must flush all buffered + delayed frames.
    sink.drain(&cancel).unwrap();
    assert_eq!(sink.measurement().downstream_queue_frames, Some(0));
    let captured = state.lock().unwrap();
    assert_eq!(captured.samples.len() / 2, length * 48_000 / 44_100);
    assert_eq!(captured.drains, 1);
}

#[test]
fn eof_length_partial_acceptance_and_current_tail_gain() {
    let cancel = AtomicBool::new(false);
    for length in [0, 1, 17, 511, 512, 513, 1024, 1301] {
        let (mut sink, state, gain) = setup(44_100, 48_000, 2, 17);
        let samples: Vec<_> = (0..length)
            .flat_map(|n| [n as f32 / 2048.0, -(n as f32) / 4096.0])
            .collect();
        feed(sink.as_mut(), &samples, 2, &gain, &cancel);
        let before = state.lock().unwrap().gain.len();
        gain.store(0.125_f32.to_bits(), Ordering::Release);
        drain(sink.as_mut(), &cancel);
        let captured = state.lock().unwrap();
        assert_eq!(captured.samples.len() / 2, length * 48_000 / 44_100);
        assert!(captured.gain[before..].iter().all(|g| *g == 0.125));
        assert!(
            captured
                .samples
                .as_chunks::<2>()
                .0
                .iter()
                .all(|s| (s[0] + s[1] * 2.0).abs() < 1e-6)
        );
        let count = captured.samples.len();
        drop(captured);
        sink.drain(&cancel).unwrap();
        assert_eq!(
            state.lock().unwrap().samples.len(),
            count,
            "EOF must be idempotent"
        );
        assert_eq!(sink.measurement().converter_delay_frames, 0);
    }
}

#[test]
fn flush_resets_history_and_cancelled_drain_retains_tail() {
    let cancel = AtomicBool::new(false);
    let (mut sink, state, gain) = setup(48_000, 44_100, 1, 13);
    feed(sink.as_mut(), &[0.75; 700], 1, &gain, &cancel);
    cancel.store(true, Ordering::Release);
    sink.drain(&cancel).unwrap();
    cancel.store(false, Ordering::Release);
    drain(sink.as_mut(), &cancel);
    assert_eq!(state.lock().unwrap().samples.len(), 700 * 44_100 / 48_000);
    sink.flush().unwrap();
    sink.flush().unwrap();
    feed(sink.as_mut(), &[0.0; 700], 1, &gain, &cancel);
    drain(sink.as_mut(), &cancel);
    assert!(
        state
            .lock()
            .unwrap()
            .samples
            .iter()
            .all(|sample| *sample == 0.0)
    );
}

fn convert(samples: &[f32], input: u32, output: u32) -> Vec<f32> {
    let cancel = AtomicBool::new(false);
    let (mut sink, state, gain) = setup(input, output, 1, usize::MAX);
    feed(sink.as_mut(), samples, 1, &gain, &cancel);
    drain(sink.as_mut(), &cancel);
    state.lock().unwrap().samples.clone()
}

fn sine_fit(samples: &[f32], start: usize, rate: u32, frequency: f64) -> (f64, f64) {
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, &sample) in samples.iter().enumerate() {
        let phase = std::f64::consts::TAU * frequency * (i + start) as f64 / f64::from(rate);
        let (sin, cos) = phase.sin_cos();
        ss += sin * sin;
        cc += cos * cos;
        sc += sin * cos;
        ys += f64::from(sample) * sin;
        yc += f64::from(sample) * cos;
    }
    let determinant = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / determinant;
    let b = (yc * ss - ys * sc) / determinant;
    (a.hypot(b), b.atan2(a))
}

#[test]
fn bandlimited_tones_and_near_nyquist_alias_rejection() {
    let frames = 48_000;
    for frequency in [100.0, 1000.0, 10_000.0, 18_000.0, 23_000.0] {
        let input: Vec<_> = (0..frames)
            .map(|n| (0.5 * (std::f64::consts::TAU * frequency * n as f64 / 48_000.0).sin()) as f32)
            .collect();
        let output = convert(&input, 48_000, 44_100);
        let region = &output[512..output.len() - 512];
        let (amplitude, _) = sine_fit(region, 512, 44_100, frequency);
        if frequency <= 18_000.0 {
            assert!(
                (amplitude - 0.5).abs() < 0.00005,
                "{frequency}: amplitude {amplitude}"
            );
        } else {
            assert!(amplitude < 0.00005, "out-of-band alias {amplitude}");
        }
        eprintln!("conversion {frequency} Hz amplitude {amplitude:.9}");
    }
}

#[test]
fn nearby_full_precision_retains_low_level_signal_better_than_native_s16() {
    let amplitude = 0.00001;
    let input: Vec<_> = (0..44_100)
        .map(|n| (amplitude * (std::f64::consts::TAU * 997.0 * n as f64 / 44_100.0).sin()) as f32)
        .collect();
    let output = convert(&input, 44_100, 48_000);
    let (actual, phase) = sine_fit(&output[512..output.len() - 512], 512, 48_000, 997.0);
    let mut processor = RenderProcessor::new(48_000, output.len(), true);
    let mut packed = vec![0; output.len() * 3];
    processor.pack(
        &mut packed,
        AudioFrames::F32 { samples: &output },
        1,
        PcmTarget::S24PackedLe,
        1.0,
    );
    let mut conversion_error = 0.0;
    for (i, word) in packed[512 * 3..packed.len() - 512 * 3]
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
    {
        let reference =
            amplitude * (std::f64::consts::TAU * 997.0 * (i + 512) as f64 / 48_000.0 + phase).sin();
        let integer = i32::from_le_bytes([
            word[0],
            word[1],
            word[2],
            if word[2] & 0x80 != 0 { 0xff } else { 0 },
        ]);
        let quantized = f64::from(integer) / 8_388_608.0;
        conversion_error += (quantized - reference).powi(2);
    }
    let converted_rms = (conversion_error / (output.len() - 1024) as f64).sqrt();
    let native_rms = (input
        .iter()
        .map(|&sample| {
            let sample = f64::from(sample);
            ((sample * 32768.0).round() / 32768.0 - sample).powi(2)
        })
        .sum::<f64>()
        / input.len() as f64)
        .sqrt();
    assert!((actual - amplitude).abs() < 1e-9);
    assert!(
        converted_rms < native_rms / 100.0,
        "converted {converted_rms}; native16 {native_rms}"
    );
    eprintln!(
        "low-level 997Hz: native16 RMS {native_rms:.10}, nearby48k/24 RMS {converted_rms:.10}; ratio {:.1}",
        native_rms / converted_rms
    );
}

#[test]
fn swept_signal_matches_independent_long_windowed_sinc_reference() {
    let rate_in = 48_000.0;
    let rate_out = 44_100.0;
    let chirp =
        |time: f64| 0.4 * (std::f64::consts::TAU * (100.0 * time + 8000.0 * time * time)).sin();
    let input: Vec<_> = (0..48_000)
        .map(|i| chirp(i as f64 / rate_in) as f32)
        .collect();
    let tone: Vec<_> = (0..48_000)
        .map(|i| (0.4 * (std::f64::consts::TAU * 1000.0 * i as f64 / rate_in).sin()) as f32)
        .collect();
    let tone_output = convert(&tone, rate_in as u32, rate_out as u32);
    let (_, phase) = sine_fit(
        &tone_output[512..tone_output.len() - 512],
        512,
        rate_out as u32,
        1000.0,
    );
    let shift = phase / (std::f64::consts::TAU * 1000.0 / rate_out);
    let output = convert(&input, rate_in as u32, rate_out as u32);
    let cutoff = 0.97 * rate_out / rate_in;
    let mut error = 0.0_f64;
    let mut maximum = 0.0_f64;
    let mut count = 0;
    for index in (1024..output.len() - 1024).step_by(37) {
        let at = (index as f64 + shift) * rate_in / rate_out;
        let center = at.floor() as isize;
        let (mut reference, mut norm) = (0.0, 0.0);
        for n in center - 511..=center + 512 {
            let distance = at - n as f64;
            let x = std::f64::consts::PI * distance * cutoff;
            let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
            let window = 0.42
                + 0.5 * (std::f64::consts::TAU * distance / 1024.0).cos()
                + 0.08 * (2.0 * std::f64::consts::TAU * distance / 1024.0).cos();
            let weight = cutoff * sinc * window;
            reference += chirp(n as f64 / rate_in) * weight;
            norm += weight;
        }
        let delta = f64::from(output[index]) - reference / norm;
        error += delta * delta;
        maximum = maximum.max(delta.abs());
        count += 1;
    }
    let rms = (error / count as f64).sqrt();
    assert!(
        rms < 0.0001 && maximum < 0.001,
        "sweep rms {rms}, max {maximum}, shift {shift}"
    );
    eprintln!(
        "100..16.1kHz sweep vs independent1024-tap f64 reference: rms {rms:.9}, max {maximum:.9}, fractional output alignment {shift:.6}"
    );
}

#[test]
fn impulse_peak_is_at_delay_compensated_origin() {
    let mut input = vec![0.0; 2048];
    input[800] = 1.0;
    let output = convert(&input, 44_100, 48_000);
    let peak = output
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap()
        .0;
    assert!(peak.abs_diff(800 * 48_000 / 44_100) <= 1, "peak {peak}");
}
