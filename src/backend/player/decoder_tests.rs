use super::*;
use decibri_decode::{AudioSpec, FlacReader, FlacWriter};
use md5::{Digest as _, Md5};

fn fixtures_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures")
}

#[test]
fn flac_integer_decode_matches_streaminfo_md5_for_all_codec_fixtures() {
    let mut tested = 0_usize;
    let mut entries: Vec<_> = std::fs::read_dir(fixtures_dir())
        .expect("read fixtures dir")
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (name.starts_with("codec-") || name == "pipeline-pcm16-mono.flac")
                && name.ends_with(".flac")
        })
        .collect();
    entries.sort();

    for path in entries {
        let raw_file = std::fs::read(&path).expect("read flac fixture");
        let expected_info = *FlacReader::new(&raw_file)
            .expect("parse flac")
            .stream_info();
        let expected_md5 = expected_info.md5.expect("fixture has md5");

        let mut dec = PlayerDecoder::open(&path).expect("open fixture");
        assert!(dec.is_lossless());
        assert_eq!(dec.sample_rate(), expected_info.spec.sample_rate);
        assert_eq!(dec.channels(), expected_info.spec.channels);
        assert_eq!(dec.bits_per_sample(), expected_info.bits_per_sample);

        let width = usize::from(dec.bits_per_sample().div_ceil(8));
        let mut pcm_bytes = Vec::new();
        while let Some(frames) = dec.next_chunk(64).expect("decode chunk") {
            let AudioFrames::I32 { samples, .. } = frames else {
                panic!("expected integer PCM for FLAC")
            };
            for &s in samples {
                pcm_bytes.extend_from_slice(&s.to_le_bytes()[..width]);
            }
        }
        let actual_md5: [u8; 16] = Md5::digest(&pcm_bytes).into();
        assert_eq!(
            actual_md5,
            expected_md5,
            "MD5 mismatch for {}",
            path.display()
        );
        tested += 1;
    }
    assert!(
        tested >= 14,
        "expected all codec-*.flac fixtures, verified {tested}"
    );
}

fn decode_all_flac(path: &Path) -> (u16, Vec<i32>) {
    let mut dec = PlayerDecoder::open(path).expect("open flac");
    let ch = dec.channels();
    let mut out = Vec::new();
    while let Some(chunk) = dec.next_chunk(512).expect("chunk") {
        let AudioFrames::I32 { samples, .. } = chunk else {
            panic!("expected i32")
        };
        out.extend_from_slice(samples);
    }
    (ch, out)
}

#[test]
fn flac_seek_to_sample_is_bit_exact() {
    let fixture = fixtures_dir().join("codec-24-192000-2.flac");
    let (f_ch, f_all) = decode_all_flac(&fixture);
    for target in [0_u64, 1, 109, 216] {
        let mut dec = PlayerDecoder::open(&fixture).unwrap();
        dec.seek_to_sample(target).unwrap();
        let mut got = Vec::new();
        while let Some(AudioFrames::I32 { samples, .. }) = dec.next_chunk(37).unwrap() {
            got.extend_from_slice(samples);
        }
        assert_eq!(
            &got[..],
            &f_all[target as usize * usize::from(f_ch)..],
            "fixture seek {target}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let big_path = dir.path().join("multi.flac");
    let total_frames = 32_768_usize;
    let ch = 2_usize;
    let scale = (1_u32 << 23) as f32;
    let mut floats = Vec::with_capacity(total_frames * ch);
    for i in 0..total_frames {
        let l = ((((i * 7919) % 16384) as i32 - 8192) << 9) as f32 / scale;
        let r = ((((i * 3571) % 16384) as i32 - 8192) << 9) as f32 / scale;
        floats.push(l);
        floats.push(r);
    }
    let flac_bytes = FlacWriter::new(AudioSpec::new(48_000, 2), 24)
        .with_level(0)
        .to_bytes(&floats)
        .unwrap();
    assert!(
        flac_bytes.len() > 65_536,
        "ensure binary search executes across blocks"
    );
    std::fs::write(&big_path, flac_bytes).unwrap();

    let (m_ch, m_all) = decode_all_flac(&big_path);
    for target in [0_u64, 4096, 12_345, 28_999] {
        let mut dec = PlayerDecoder::open(&big_path).unwrap();
        dec.seek_to_sample(target).unwrap();
        let mut got = Vec::new();
        while let Some(AudioFrames::I32 { samples, .. }) = dec.next_chunk(1024).unwrap() {
            got.extend_from_slice(samples);
        }
        assert_eq!(
            &got[..],
            &m_all[target as usize * usize::from(m_ch)..],
            "multi-frame FLAC seek {target}"
        );
    }

    // Non-multiple-of-blocksize FLAC where STREAMINFO min_blocksize != max_blocksize
    let uneven_path = dir.path().join("uneven.flac");
    let uneven_frames = 35_123_usize;
    let mut uneven_floats = Vec::with_capacity(uneven_frames * ch);
    for i in 0..uneven_frames {
        let l = ((((i * 6151) % 16384) as i32 - 8192) << 9) as f32 / scale;
        let r = ((((i * 2971) % 16384) as i32 - 8192) << 9) as f32 / scale;
        uneven_floats.push(l);
        uneven_floats.push(r);
    }
    let mut uneven_bytes = FlacWriter::new(AudioSpec::new(48_000, 2), 24)
        .with_level(0)
        .to_bytes(&uneven_floats)
        .unwrap();
    // Explicitly simulate STREAMINFO min_blocksize (16) != max_blocksize (4096) as written by common encoders
    uneven_bytes[8..10].copy_from_slice(&16_u16.to_be_bytes());
    std::fs::write(&uneven_path, uneven_bytes).unwrap();

    let (u_ch, u_all) = decode_all_flac(&uneven_path);
    for target in [0_u64, 1500, 8192, 19_999, 34_500] {
        let mut dec = PlayerDecoder::open(&uneven_path).unwrap();
        dec.seek_to_sample(target).unwrap();
        let mut got = Vec::new();
        while let Some(AudioFrames::I32 { samples, .. }) = dec.next_chunk(480).unwrap() {
            got.extend_from_slice(samples);
        }
        assert_eq!(
            &got[..],
            &u_all[target as usize * usize::from(u_ch)..],
            "uneven min_bs!=max_bs FLAC seek {target}"
        );
    }
}

fn push_bits(buf: &mut [u8], bit_pos: &mut usize, val: u32, bits: usize) {
    for i in (0..bits).rev() {
        if (val >> i) & 1 == 1 {
            buf[*bit_pos / 8] |= 1 << (7 - (*bit_pos % 8));
        }
        *bit_pos += 1;
    }
}

fn synth_mp3_bytes(frame_count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame_count * 417);
    for idx in 0..frame_count {
        let mut frame = vec![0_u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0xc4]); // MPEG1 L3 128k 44.1kHz mono
        let mut bp = 32_usize; // after 4-byte header
        push_bits(&mut frame, &mut bp, 0, 9); // main_data_begin = 0
        push_bits(&mut frame, &mut bp, 0, 5); // private_bits
        push_bits(&mut frame, &mut bp, 0, 4); // scfsi
        for gr in 0..2 {
            let gain = 175 + ((idx * 3 + gr) % 35) as u32;
            push_bits(&mut frame, &mut bp, 8, 12); // part2_3_length = 8 bits
            push_bits(&mut frame, &mut bp, 0, 9); // big_values = 0
            push_bits(&mut frame, &mut bp, gain, 8);
            push_bits(&mut frame, &mut bp, 0, 4); // scalefac_compress
            push_bits(&mut frame, &mut bp, 0, 1); // window_switching_flag
            push_bits(&mut frame, &mut bp, 0, 15); // table_select
            push_bits(&mut frame, &mut bp, 0, 7); // region0/1
            push_bits(&mut frame, &mut bp, 0, 2); // preflag, scalefac_scale
            push_bits(&mut frame, &mut bp, 1, 1); // count1table_select = 1 (quadtable B)
        }
        // Main data starts at byte 21: codeword '0000' (+1,+1,+1,+1) + 4 signs -> byte 0x00 per granule
        frame[21] = 0x00;
        frame[22] = 0x00;
        out.extend_from_slice(&frame);
    }
    out
}

#[test]
fn mp3_seek_to_sample_is_sample_accurate_with_nonzero_signal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.mp3");
    std::fs::write(&path, synth_mp3_bytes(16)).unwrap();

    let mut dec = PlayerDecoder::open(&path).unwrap();
    assert!(!dec.is_lossless());
    let ch = usize::from(dec.channels());
    let mut full = Vec::new();
    while let Some(AudioFrames::F32 { samples }) = dec.next_chunk(512).unwrap() {
        full.extend_from_slice(samples);
    }
    assert!(
        full.iter().any(|&s| s.abs() > 1e-4),
        "synthesized MP3 must emit non-silent PCM"
    );
    assert!(full.len() / ch >= 12_000);

    for target in [0_u64, 1152, 2500, 5760, 11_000] {
        dec.seek_to_sample(target).unwrap();
        let mut got = Vec::new();
        while let Some(AudioFrames::F32 { samples }) = dec.next_chunk(333).unwrap() {
            got.extend_from_slice(samples);
        }
        let exp = &full[target as usize * ch..];
        let got_bits: Vec<u32> = got.iter().map(|s| s.to_bits()).collect();
        let exp_bits: Vec<u32> = exp.iter().map(|s| s.to_bits()).collect();
        assert_eq!(
            got_bits, exp_bits,
            "MP3 sample-accurate seek failed at sample {target}"
        );
    }
    assert!(
        PlayerDecoder::open(dir.path()).is_err(),
        "directories must be rejected as non-regular"
    );
}
