use super::*;
use decibri_decode::{AudioSpec, FlacReader as OracleReader, FlacStreamInfo, FlacWriter};
use sha2::{Digest as _, Sha256};

const FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/codec-24-192000-2.flac");

fn decode_pcm_hashes(bytes: &[u8]) -> ([u8; 16], [u8; 32]) {
    let reader = OracleReader::new(bytes).unwrap();
    let info = *reader.stream_info();
    let decoded = reader.decode_to_end().unwrap();
    let scale = (1u32 << (info.bits_per_sample - 1)) as f32;
    let width = usize::from(info.bits_per_sample.div_ceil(8));
    let mut raw = Vec::with_capacity(decoded.samples().len() * width);
    for &sample in decoded.samples() {
        raw.extend_from_slice(&((sample * scale) as i32).to_le_bytes()[..width]);
    }
    let md5: [u8; 16] = Md5::digest(&raw).into();
    let sha: [u8; 32] = Sha256::digest(&raw).into();
    (md5, sha)
}

fn read_frame_size_bounds(bytes: &[u8]) -> (u32, u32) {
    let min_fs = u32::from_be_bytes([0, bytes[12], bytes[13], bytes[14]]);
    let max_fs = u32::from_be_bytes([0, bytes[15], bytes[16], bytes[17]]);
    (min_fs, max_fs)
}

fn write_int_flac(path: &Path, sample_rate: u32, channels: u8, bits: u8, pcm: &[i32]) {
    let scale = (1u32 << (bits - 1)) as f32;
    let floats: Vec<f32> = pcm.iter().map(|&s| s as f32 / scale).collect();
    let bytes = FlacWriter::new(AudioSpec::new(sample_rate, u16::from(channels)), bits)
        .with_level(0)
        .to_bytes(&floats)
        .unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn decoder_batches_stop_before_the_next_sync_candidate() {
    let data = [0xff, 0xfa, 0xff, 0xf8, 0xff, 0xf9, 0xff, 0xf8, 0xff];
    let batch = decoder_batch(&data, 2);
    assert_eq!(batch, &data[..6]);
    assert_eq!(decoder_batch(&data[batch.len()..], 2), &data[6..]);
}

#[test]
fn crc_matches_rfc9639_worked_vectors() {
    assert_eq!(rice::crc8(&[0x00]), 0x00);
    assert_eq!(rice::crc8(&[0x01]), 0x07);
    assert_eq!(rice::crc16(&[0x00]), 0x0000);
    assert_eq!(rice::crc16(&[0x01]), 0x8005);
    let mut big = vec![0xA5u8; 123];
    big[0] = 0x01;
    let mut slow = 0u16;
    for &b in &big {
        slow ^= u16::from(b) << 8;
        for _ in 0..8 {
            slow = if slow & 0x8000 != 0 {
                (slow << 1) ^ 0x8005
            } else {
                slow << 1
            };
        }
    }
    assert_eq!(rice::crc16(&big), slow);
}

#[tokio::test]
async fn verifies_dense_silent_frames_with_a_split_sync_code() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("silent.flac");
    let info = FlacStreamInfo::from_block(&FIXTURE[8..STREAMINFO_SIZE]).unwrap();
    let silence = vec![0.0; PCM_BATCH_SAMPLES * 4];
    let original = FlacWriter::new(info.spec, 24)
        .with_level(0)
        .to_bytes(&silence)
        .unwrap();

    let mut padded = original[..STREAMINFO_SIZE].to_vec();
    padded[4] &= 0x7f;
    let padding = (READ_BUFFER_BYTES - 1 - STREAMINFO_SIZE - 4) as u32;
    padded.push(0x81);
    padded.extend_from_slice(&padding.to_be_bytes()[1..]);
    padded.resize(READ_BUFFER_BYTES - 1, 0);
    padded.extend_from_slice(&original[STREAMINFO_SIZE..]);
    assert_eq!(padded[READ_BUFFER_BYTES - 1], 0xff);
    assert!(padded.len() < READ_BUFFER_BYTES * 2);
    std::fs::write(&path, &padded).unwrap();
    verify(&path, &CancellationToken::new()).await.unwrap();
}

#[tokio::test]
async fn repairs_reference_fixtures_without_changing_frames() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input.flac");
    let output = directory.path().join("stage.flac");
    File::create(&output).unwrap();
    let token = CancellationToken::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures");
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let path = entry.unwrap().path();
        if !path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("codec-")
            || path.extension().is_none_or(|e| e != "flac")
        {
            continue;
        }
        let original = std::fs::read(&path).unwrap();
        verify(&path, &token).await.unwrap();
        let mut missing = original.clone();
        missing[MD5_OFFSET..STREAMINFO_SIZE].fill(0);
        set_sample_count((&mut missing[..STREAMINFO_SIZE]).try_into().unwrap(), 0);
        std::fs::write(&input, &missing).unwrap();
        assert_eq!(
            verify(&input, &token).await.unwrap_err().code,
            "flac_verification"
        );
        repair(&input, &output, &token).await.unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), original, "{path:?}");
        assert_eq!(std::fs::read(&input).unwrap(), missing);
        verify(&output, &token).await.unwrap();
    }
}

#[tokio::test]
async fn encodes_all_reference_fixtures_preserving_pcm_hashes_and_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("encoded.flac");
    let token = CancellationToken::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures");
    let mut checked = 0usize;
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if path.extension().is_none_or(|e| e != "flac")
            || (!name.starts_with("codec-") && name != "pipeline-pcm16-mono.flac")
        {
            continue;
        }
        checked += 1;
        let original = std::fs::read(&path).unwrap();
        let (expected_md5, expected_sha) = decode_pcm_hashes(&original);
        encode(&path, &output, &token).await.unwrap();
        verify(&output, &token).await.unwrap();

        let encoded = std::fs::read(&output).unwrap();
        let (actual_md5, actual_sha) = decode_pcm_hashes(&encoded);
        assert_eq!(actual_md5, expected_md5, "{path:?}");
        assert_eq!(actual_sha, expected_sha, "{path:?}");
        let (min_fs, max_fs) = read_frame_size_bounds(&encoded);
        assert!(min_fs > 0 && min_fs <= max_fs, "{path:?}");
    }
    assert_eq!(checked, 15);
}

#[tokio::test]
async fn encodes_exhaustive_channel_and_waveform_matrix() {
    let directory = tempfile::tempdir().unwrap();
    let token = CancellationToken::new();
    let configs: &[(u8, u8, u32)] = &[
        (1, 16, 44_100),
        (2, 16, 48_000),
        (3, 24, 48_000),
        (4, 24, 88_200),
        (6, 24, 96_000),
        (8, 24, 192_000),
    ];
    let frames = 5_000usize;
    for &(channels, bits, sr) in configs {
        let ceiling = (1i32 << (bits - 1)) - 1;
        let floor = -(1i32 << (bits - 1));
        for pattern in ["silence", "square", "noise", "sweep"] {
            let mut pcm = Vec::with_capacity(frames * usize::from(channels));
            let mut seed = 0x1234_5678_9abc_def0u64;
            for f in 0..frames {
                for c in 0..usize::from(channels) {
                    let s = match pattern {
                        "silence" => 0,
                        "square" => {
                            if ((f / 32) + c) % 2 == 0 {
                                ceiling
                            } else {
                                floor
                            }
                        }
                        "noise" => {
                            seed = seed
                                .wrapping_mul(6364136223846793005)
                                .wrapping_add(1442695040888963407);
                            let raw = ((seed >> 32) as i32) >> (32 - bits);
                            raw.clamp(floor, ceiling)
                        }
                        _ => {
                            let phase = (f as f64) * (0.01 + 0.002 * (c as f64));
                            let base = (phase.sin() * (ceiling as f64 * 0.85)) as i32;
                            if c == 1 {
                                base + ((f as i32 % 17) - 8)
                            } else {
                                base
                            }
                        }
                    };
                    pcm.push(s.clamp(floor, ceiling));
                }
            }
            let src = directory.path().join("in.flac");
            let dst = directory.path().join("out.flac");
            write_int_flac(&src, sr, channels, bits, &pcm);
            let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
            encode(&src, &dst, &token).await.unwrap();
            verify(&dst, &token).await.unwrap();
            let encoded = std::fs::read(&dst).unwrap();
            let (act_md5, act_sha) = decode_pcm_hashes(&encoded);
            assert_eq!(act_md5, exp_md5, "{channels}ch {bits}b {sr}Hz {pattern}");
            assert_eq!(act_sha, exp_sha, "{channels}ch {bits}b {sr}Hz {pattern}");
            let (min_fs, max_fs) = read_frame_size_bounds(&encoded);
            assert!(min_fs > 0 && min_fs <= max_fs);
        }
    }
}

#[tokio::test]
async fn encodes_24_bit_stereo_side_25_bit_extrema() {
    let directory = tempfile::tempdir().unwrap();
    let src = directory.path().join("side25_in.flac");
    let dst = directory.path().join("side25_out.flac");
    let mut pcm = Vec::with_capacity(4096 * 2);
    for i in 0u32..4096 {
        let (l, r) = match i % 4 {
            0 => (8_388_607, -8_388_608), // Side = +16_777_215 (25-bit max)
            1 => (-8_388_608, 8_388_607), // Side = -16_777_215 (25-bit min)
            2 => (-8_388_608, -8_388_608),
            _ => (8_388_607, 8_388_606),
        };
        pcm.push(l);
        pcm.push(r);
    }
    write_int_flac(&src, 192_000, 2, 24, &pcm);
    let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
    encode(&src, &dst, &CancellationToken::new()).await.unwrap();
    verify(&dst, &CancellationToken::new()).await.unwrap();
    let (act_md5, act_sha) = decode_pcm_hashes(&std::fs::read(&dst).unwrap());
    assert_eq!(act_md5, exp_md5);
    assert_eq!(act_sha, exp_sha);
}

#[test]
fn simd_and_scalar_kernels_match_bit_exact_and_ratio() {
    let mut samples = Vec::with_capacity(4096);
    for i in 0u32..4096 {
        let t = i as f64;
        let v = ((t * 0.031).sin() * 6_000_000.0 + (t * 0.11).cos() * 1_500_000.0) as i32;
        samples.push(v);
    }
    let coeffs = [1200i32, -750, 310, -90, 45, -18, 9, -4, 2, -1, 1, -1];
    for order in [1usize, 4, 8, 12] {
        for shift in [0u32, 7, 10, 15] {
            let mut scalar_res = Vec::new();
            let mut simd_res = Vec::new();
            let scalar_ok = lpc_simd::compute_lpc_residuals(
                &samples,
                &coeffs[..order],
                shift,
                24,
                &mut scalar_res,
                lpc_simd::SimdKernel::Scalar,
            );
            let simd_ok = lpc_simd::compute_lpc_residuals(
                &samples,
                &coeffs[..order],
                shift,
                24,
                &mut simd_res,
                lpc_simd::SimdKernel::detect(),
            );
            assert_eq!(
                simd_ok, scalar_ok,
                "overflow flag mismatch order={order} shift={shift}"
            );
            if shift >= 10 {
                assert!(
                    scalar_ok,
                    "realistic shift={shift} order={order} must not overflow"
                );
            }
            if scalar_ok {
                assert_eq!(simd_res, scalar_res, "order={order} shift={shift}");
            }
        }
    }
    // Verify exact `[-i32::MAX, i32::MAX]` overflow detection parity across SIMD and Scalar.
    let overflow_samples = [8_000_000i32; 64];
    let overflow_coeffs = [1000i32; 4];
    let mut scalar_res = Vec::new();
    let mut simd_res = Vec::new();
    assert!(!lpc_simd::compute_lpc_residuals(
        &overflow_samples,
        &overflow_coeffs,
        0,
        24,
        &mut scalar_res,
        lpc_simd::SimdKernel::Scalar,
    ));
    assert!(!lpc_simd::compute_lpc_residuals(
        &overflow_samples,
        &overflow_coeffs,
        0,
        24,
        &mut simd_res,
        lpc_simd::SimdKernel::detect(),
    ));
    let samples16: Vec<i32> = samples.iter().map(|&v| v >> 8).collect();
    let coeffs16 = [2048i32, -1024, 512, -256, 128, -64, 32, -16, 8, -4, 2, -1];
    for order in [1usize, 4, 8, 12] {
        let mut scalar_res = Vec::new();
        let mut simd_res = Vec::new();
        assert!(lpc_simd::compute_lpc_residuals(
            &samples16,
            &coeffs16[..order],
            10,
            16,
            &mut scalar_res,
            lpc_simd::SimdKernel::Scalar,
        ));
        assert!(lpc_simd::compute_lpc_residuals(
            &samples16,
            &coeffs16[..order],
            10,
            16,
            &mut simd_res,
            lpc_simd::SimdKernel::detect(),
        ));
        assert_eq!(simd_res, scalar_res, "16-bit order={order}");
    }
    let mut stereo_pcm = Vec::with_capacity(4096 * 2);
    for i in 0u32..4096 {
        let t = i as f64;
        let dither = ((i.wrapping_mul(1103515245).wrapping_add(12345) >> 16) & 0x3FF) as i32 - 512;
        let l = ((t * 0.025).sin() * 5_000_000.0
            + (t * 0.09).cos() * 1_000_000.0
            + (t * 0.21).sin() * 350_000.0) as i32
            + dither;
        let r = l - ((t * 0.05).sin() * 200_000.0) as i32 + (dither >> 2);
        stereo_pcm.push(l);
        stereo_pcm.push(r);
    }
    let mut scalar_sc = frame_enc::WorkerScratch::with_kernel(lpc_simd::SimdKernel::Scalar);
    let mut simd_sc = frame_enc::WorkerScratch::with_kernel(lpc_simd::SimdKernel::detect());
    let mut scalar_frame = Vec::new();
    let mut simd_frame = Vec::new();
    let encode_interleaved = |out: &mut Vec<u8>, sc: &mut frame_enc::WorkerScratch| {
        let n = stereo_pcm.len() / 2;
        let mut chans = [Vec::with_capacity(n), Vec::with_capacity(n)];
        for &[l, r] in stereo_pcm.as_chunks::<2>().0 {
            chans[0].push(l);
            chans[1].push(r);
        }
        frame_enc::encode_frame_planar(&chans, n, 24, 192_000, 0, out, sc);
    };
    encode_interleaved(&mut scalar_frame, &mut scalar_sc);
    encode_interleaved(&mut simd_frame, &mut simd_sc);
    let raw_bytes = (stereo_pcm.len() * 3) as f64;
    let ratio_diff = (simd_frame.len() as f64 - scalar_frame.len() as f64).abs() / raw_bytes;
    assert!(
        ratio_diff <= 0.0005,
        "compression ratio diff {ratio_diff} exceeded 0.05%"
    );
}

#[tokio::test]
async fn rejects_bad_metadata_integrity_and_format() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("input.flac");
    let output = directory.path().join("stage.flac");
    File::create(&output).unwrap();
    let token = CancellationToken::new();
    let mut invalid_inputs = Vec::new();

    let mut bad_md5 = FIXTURE.to_vec();
    bad_md5[MD5_OFFSET] ^= 1;
    invalid_inputs.push(("incorrect checksum", bad_md5));

    let mut bad_length = FIXTURE.to_vec();
    bad_length[25] ^= 1;
    invalid_inputs.push(("incorrect sample count", bad_length));

    let mut bad_metadata = FIXTURE.to_vec();
    bad_metadata[7] = 33;
    invalid_inputs.push(("incorrect STREAMINFO length", bad_metadata));

    let mut bad_depth = FIXTURE.to_vec();
    bad_depth[21] &= 0x0f;
    bad_depth[21] |= 0xf0;
    invalid_inputs.push(("unsupported bit depth", bad_depth));

    let mut bad_channels = FIXTURE.to_vec();
    bad_channels[20] ^= 0x02;
    invalid_inputs.push(("frame channel count mismatch", bad_channels));

    let mut bad_crc = FIXTURE.to_vec();
    *bad_crc.last_mut().unwrap() ^= 1;
    invalid_inputs.push(("bad frame CRC", bad_crc));

    invalid_inputs.push(("truncated frame", FIXTURE[..FIXTURE.len() - 1].to_vec()));
    invalid_inputs.push(("trailing bytes", [FIXTURE, b"junk"].concat()));

    for (name, bytes) in invalid_inputs {
        std::fs::write(&input, bytes).unwrap();
        assert_eq!(
            repair(&input, &output, &token).await.unwrap_err().code,
            "flac_source",
            "{name}"
        );
        let err = encode(&input, &output, &token).await.unwrap_err();
        assert_eq!(err.code, "flac_source", "{name}");
        assert!(!err.retryable, "{name}");
        assert_eq!(
            verify(&input, &token).await.unwrap_err().code,
            "flac_verification",
            "{name}"
        );
    }

    std::fs::write(&input, FIXTURE).unwrap();
    assert_eq!(
        encode(&input, &input, &token).await.unwrap_err().code,
        "flac_source"
    );
}

#[tokio::test]
async fn cancellation_waits_for_the_worker_and_allows_another_job() {
    let cancel = CancellationToken::new();
    let (started, wait_for_start) = tokio::sync::oneshot::channel();
    let (stopped, wait_for_stop) = tokio::sync::oneshot::channel();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        run(&task_cancel, move |work| {
            started.send(()).unwrap();
            loop {
                if let Err(error) = work.check() {
                    stopped.send(()).unwrap();
                    return Err(error);
                }
                std::thread::park_timeout(Duration::from_millis(1));
            }
        })
        .await
    });
    wait_for_start.await.unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures/codec-24-192000-2.flac");
    verify(&fixture, &CancellationToken::new()).await.unwrap();
    cancel.cancel();
    assert_eq!(
        task.await.unwrap().unwrap_err().code,
        MediaError::cancelled().code
    );
    wait_for_stop.await.unwrap();
    assert_eq!(
        verify(&fixture, &cancel).await.unwrap_err().code,
        MediaError::cancelled().code
    );
    let out = tempfile::tempdir().unwrap().path().join("cancelled.flac");
    assert_eq!(
        encode(&fixture, &out, &cancel).await.unwrap_err().code,
        MediaError::cancelled().code
    );
}

#[test]
fn expired_deadline_is_reported() {
    let token = CancellationToken::new();
    let state = Work {
        cancel: &token,
        deadline: Instant::now(),
    };
    assert_eq!(state.check().unwrap_err().code, "flac_timeout");
}

#[tokio::test]
async fn encodes_all_zero_silence_and_mixed_silence_escape_partitions() {
    let dir = tempfile::tempdir().unwrap();
    let token = CancellationToken::new();
    for &(channels, bits, sr) in &[(1u8, 16u8, 44_100u32), (2, 24, 192_000)] {
        let mut pcm = vec![0i32; 16_384 * usize::from(channels)];
        // Trigger non-constant frame with huge silent partition runs (Rice zero escape).
        pcm[0] = 17;
        let last = pcm.len() - 1;
        pcm[last] = -9;
        let src = dir.path().join("mixed_silence.flac");
        let dst = dir.path().join("mixed_silence_out.flac");
        write_int_flac(&src, sr, channels, bits, &pcm);
        let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
        encode(&src, &dst, &token).await.unwrap();
        verify(&dst, &token).await.unwrap();
        let (act_md5, act_sha) = decode_pcm_hashes(&std::fs::read(&dst).unwrap());
        assert_eq!(act_md5, exp_md5);
        assert_eq!(act_sha, exp_sha);

        let pure_zero = vec![0i32; 16_384 * usize::from(channels)];
        write_int_flac(&src, sr, channels, bits, &pure_zero);
        let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
        encode(&src, &dst, &token).await.unwrap();
        verify(&dst, &token).await.unwrap();
        let (act_md5, act_sha) = decode_pcm_hashes(&std::fs::read(&dst).unwrap());
        assert_eq!(act_md5, exp_md5);
        assert_eq!(act_sha, exp_sha);
    }
}

#[tokio::test]
async fn encodes_clipped_peaks_and_nonzero_wasted_lsbs() {
    let dir = tempfile::tempdir().unwrap();
    let token = CancellationToken::new();
    let configs = [
        (
            1u8,
            16u8,
            44_100u32,
            i32::from(i16::MIN),
            i32::from(i16::MAX),
        ),
        (2, 16, 48_000, i32::from(i16::MIN), i32::from(i16::MAX)),
        (1, 24, 96_000, -(1 << 23), (1 << 23) - 1),
        (2, 24, 192_000, -(1 << 23), (1 << 23) - 1),
    ];
    for (ch, bits, sr, lo, hi) in configs {
        // Clipped peaks at exact bit-depth extrema.
        let mut clipped = Vec::with_capacity(4_096 * usize::from(ch));
        for i in 0..4_096 {
            for c in 0..usize::from(ch) {
                clipped.push(if ((i + c) % 3) == 0 { hi } else { lo });
            }
        }
        let src = dir.path().join("clipped.flac");
        let dst = dir.path().join("clipped_out.flac");
        write_int_flac(&src, sr, ch, bits, &clipped);
        let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
        encode(&src, &dst, &token).await.unwrap();
        verify(&dst, &token).await.unwrap();
        assert_eq!(
            decode_pcm_hashes(&std::fs::read(&dst).unwrap()),
            (exp_md5, exp_sha)
        );

        // Non-zero wasted LSBs (shifted left by 4 or 8 bits).
        let shift = if bits == 16 { 4 } else { 8 };
        let mut wasted = Vec::with_capacity(4_096 * usize::from(ch));
        for i in 0..4_096 {
            for c in 0..usize::from(ch) {
                let raw = (((i as f64 * 0.041).sin() * 1200.0) as i32 + c as i32 * 3) << shift;
                wasted.push(raw.clamp(lo & !((1 << shift) - 1), hi & !((1 << shift) - 1)));
            }
        }
        write_int_flac(&src, sr, ch, bits, &wasted);
        let (exp_md5, exp_sha) = decode_pcm_hashes(&std::fs::read(&src).unwrap());
        encode(&src, &dst, &token).await.unwrap();
        verify(&dst, &token).await.unwrap();
        assert_eq!(
            decode_pcm_hashes(&std::fs::read(&dst).unwrap()),
            (exp_md5, exp_sha)
        );
    }
}

#[tokio::test]
async fn rejects_corrupted_frame_headers_crcs_and_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let token = CancellationToken::new();
    let src = dir.path().join("valid.flac");
    let dst = dir.path().join("stage.flac");
    let pcm: Vec<i32> = (0..8_192).map(|i| ((i * 37) % 10_000) - 5_000).collect();
    write_int_flac(&src, 44_100, 2, 16, &pcm);
    encode(&src, &dst, &token).await.unwrap();
    let valid = std::fs::read(&dst).unwrap();

    // Locate first frame sync (0xff, 0xf8..0xf9) after STREAMINFO.
    let frame_off = STREAMINFO_SIZE;
    assert_eq!(valid[frame_off], 0xff);
    assert_eq!(valid[frame_off + 1] & 0xfe, 0xf8);

    let mut bad_sync = valid.clone();
    bad_sync[frame_off] = 0xfe;

    let mut bad_reserved = valid.clone();
    bad_reserved[frame_off + 3] |= 0x01;

    // Header CRC-8 sits right after the 1-byte UTF-8 coded number (index + 5 for frame 0).
    let mut bad_crc8 = valid.clone();
    bad_crc8[frame_off + 5] ^= 0xff;

    let mut bad_crc16 = valid.clone();
    *bad_crc16.last_mut().unwrap() ^= 0xff;

    let truncated = valid[..valid.len() - 3].to_vec();

    for (label, bytes) in [
        ("bad_sync", bad_sync),
        ("bad_reserved", bad_reserved),
        ("bad_crc8", bad_crc8),
        ("bad_crc16", bad_crc16),
        ("truncated", truncated),
    ] {
        let p = dir.path().join(format!("{label}.flac"));
        std::fs::write(&p, bytes).unwrap();
        let err = verify(&p, &token).await.unwrap_err();
        assert_eq!(err.code, "flac_verification", "{label}");
        let enc_err = encode(&p, &dir.path().join("out.flac"), &token)
            .await
            .unwrap_err();
        assert_eq!(enc_err.code, "flac_source", "{label}");
    }
}

#[tokio::test]
async fn mid_encode_cancellation_completes_promptly_and_releases_semaphore() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cancel_in.flac");
    let dst = dir.path().join("cancel_out.flac");
    let pcm: Vec<i32> = (0..192_000 * 2)
        .map(|i| ((i as f64 * 0.013).sin() * 4_000_000.0) as i32)
        .collect();
    write_int_flac(&src, 192_000, 2, 24, &pcm);

    let cancel = CancellationToken::new();
    let tok = cancel.clone();
    let src_c = src.clone();
    let dst_c = dst.clone();
    let handle = tokio::spawn(async move { encode(&src_c, &dst_c, &tok).await });
    tokio::time::sleep(Duration::from_millis(2)).await;
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("mid-encode cancellation must complete promptly")
        .unwrap();
    if let Err(err) = res {
        assert_eq!(err.code, MediaError::cancelled().code);
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        run(&CancellationToken::new(), |_| Ok(())),
    )
    .await
    .expect("semaphore permit must remain available after cancellation")
    .unwrap();
}

#[test]
fn native_decoder_matches_decibri_oracle_bit_for_bit() {
    let dir = tempfile::tempdir().unwrap();
    let token = CancellationToken::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures");
    let cancel = CancellationToken::new();
    let work = Work {
        cancel: &cancel,
        deadline: Instant::now() + CODEC_DEADLINE,
    };

    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(fixtures)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            let name = p.file_name()?.to_string_lossy().to_string();
            (p.extension().is_some_and(|ext| ext == "flac")
                && (name.starts_with("codec-") || name == "pipeline-pcm16-mono.flac"))
                .then_some(p)
        })
        .collect();

    // Also test a native re-encoded mixed Constant/Verbatim/Fixed/LPC/M-S file.
    let mixed_src = dir.path().join("mixed.flac");
    let mixed_enc = dir.path().join("mixed_enc.flac");
    let mut pcm = Vec::with_capacity(16_384 * 2);
    for i in 0..16_384 {
        let (l, r) = if i < 4096 {
            (42_000, 42_000) // Constant
        } else if i < 8192 {
            let v = ((i as f64 * 0.02).sin() * 5_000_000.0) as i32;
            (v, v + ((i % 7) - 3) * 64) // M/S + LPC
        } else {
            (
                ((i * 997) % 100_000) - 50_000,
                ((i * 577) % 100_000) - 50_000,
            )
        };
        pcm.push(l);
        pcm.push(r);
    }
    write_int_flac(&mixed_src, 96_000, 2, 24, &pcm);
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(encode(&mixed_src, &mixed_enc, &token)).unwrap();
    paths.push(mixed_enc);

    for path in paths {
        let bytes = std::fs::read(&path).unwrap();
        let oracle_reader = OracleReader::new(&bytes[..]).unwrap();
        let o_info = *oracle_reader.stream_info();
        let o_decoded = oracle_reader.decode_to_end().unwrap();
        let scale = (1u32 << (o_info.bits_per_sample - 1)) as f32;
        let expected_i32: Vec<i32> = o_decoded
            .samples()
            .iter()
            .map(|&s| (s * scale) as i32)
            .collect();

        let (mut native, _, info, _) =
            decoder::FlacReader::open(File::open(&path).unwrap(), false, false, &work).unwrap();
        let ch = usize::from(info.channels);
        let mut ch_bufs = vec![Vec::new(); ch];
        let mut actual_i32 = Vec::with_capacity(expected_i32.len());
        while let Some(got) = native.read_frame(&mut ch_bufs, &work).unwrap() {
            for i in 0..got {
                for buf in &ch_bufs[..ch] {
                    actual_i32.push(buf[i]);
                }
            }
        }
        assert_eq!(actual_i32, expected_i32, "parity mismatch for {path:?}");
    }
}
