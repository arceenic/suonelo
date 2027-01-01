use super::callback::{CallbackState, MAX_HAL_CHANNELS, render_non_interleaved};
use super::device::{
    TRANSPORT_AGGREGATE, TRANSPORT_AIRPLAY, TRANSPORT_AVB, TRANSPORT_BLUETOOTH,
    TRANSPORT_BLUETOOTH_LE, TRANSPORT_BUILT_IN, TRANSPORT_CONTINUITY_WIRED, TRANSPORT_DISPLAYPORT,
    TRANSPORT_FIREWIRE, TRANSPORT_HDMI, TRANSPORT_PCI, TRANSPORT_THUNDERBOLT, TRANSPORT_USB,
    TRANSPORT_VIRTUAL, TransportType, buffer_list_channel_sum, classify_transport,
    pick_effective_default,
};
use super::format::{
    ChannelLayoutMode, Endianness, PcmFormatDesc, PhysicalFormatCandidate, SamplePacking,
    SampleType, SourceFormatSpec, StreamMixability, asbd_to_pcm_desc, pcm_desc_to_dto,
    select_physical_format,
};
use super::lease::wait_for_property_with_hooks;
use super::pack::{
    GainMode, apply_software_gain_interleaved, apply_software_gain_non_interleaved, i24_le_to_i32,
    pack_frames_to_interleaved, ui_volume_to_linear_gain,
};
use super::sink::{CoreAudioSink, CoreAudioSinkConfig, is_device_gone, is_device_gone_or_stopped};
use super::watch::PropertyWatch;
use crate::player::dto::PcmAlignment;
use crate::player::output::AudioFrames;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

fn desc(
    rate: f64,
    bits: u32,
    bytes_per_frame: u32,
    channels: u32,
    sample_type: SampleType,
    non_mixable: bool,
) -> PcmFormatDesc {
    let packing = if (bytes_per_frame / channels.max(1)) * 8 == bits {
        SamplePacking::Packed
    } else {
        SamplePacking::LowAligned
    };
    PcmFormatDesc {
        sample_rate: rate,
        bits_per_channel: bits,
        bytes_per_frame,
        channels,
        sample_type,
        packing,
        endianness: Endianness::Little,
        layout: ChannelLayoutMode::Interleaved,
        mixability: if non_mixable {
            StreamMixability::NonMixable
        } else {
            StreamMixability::Mixable
        },
        format_flags: 0,
    }
}

fn cand(format: PcmFormatDesc, min_rate: f64, max_rate: f64) -> PhysicalFormatCandidate {
    PhysicalFormatCandidate {
        format,
        min_rate,
        max_rate,
    }
}

#[test]
fn transport_classification_rejects_wireless_virtual_and_aggregate() {
    for code in [
        TRANSPORT_BLUETOOTH,
        TRANSPORT_BLUETOOTH_LE,
        TRANSPORT_AIRPLAY,
        TRANSPORT_AGGREGATE,
        TRANSPORT_VIRTUAL,
        TRANSPORT_CONTINUITY_WIRED,
    ] {
        assert!(
            TransportType::from_fourcc(code)
                .rejection_reason()
                .is_some(),
            "expected transport 0x{code:08x} to be refused"
        );
    }
    for code in [
        TRANSPORT_BUILT_IN,
        TRANSPORT_USB,
        TRANSPORT_THUNDERBOLT,
        TRANSPORT_FIREWIRE,
        TRANSPORT_PCI,
        TRANSPORT_HDMI,
        TRANSPORT_DISPLAYPORT,
        TRANSPORT_AVB,
    ] {
        assert!(
            TransportType::from_fourcc(code)
                .rejection_reason()
                .is_none(),
            "expected physical DAC transport 0x{code:08x} to be accepted"
        );
    }
}

#[test]
fn classify_transport_maps_capabilities_and_reasons() {
    use crate::player::dto::{AudioTransportKind, BluetoothCodec};

    for code in [TRANSPORT_BLUETOOTH, TRANSPORT_BLUETOOTH_LE] {
        let cap = classify_transport(TransportType::from_fourcc(code), true, true);
        assert_eq!(cap.transport_kind, AudioTransportKind::Bluetooth);
        assert_eq!(cap.bluetooth_codec, Some(BluetoothCodec::Unknown));
        assert!(!cap.supports_exclusive);
        assert!(cap.exclusive_unavailable_reason.is_some());
    }
    let airplay = classify_transport(TransportType::AirPlay, true, true);
    assert_eq!(airplay.transport_kind, AudioTransportKind::AirPlay);
    assert!(!airplay.supports_exclusive);
    assert!(airplay.exclusive_unavailable_reason.is_some());

    for t in [
        TransportType::Aggregate,
        TransportType::Virtual,
        TransportType::ContinuityCapture,
    ] {
        let cap = classify_transport(t, true, true);
        assert_eq!(cap.transport_kind, AudioTransportKind::Virtual);
        assert!(!cap.supports_exclusive);
        assert!(cap.exclusive_unavailable_reason.is_some());
    }

    let wired_ok = classify_transport(TransportType::Usb, true, true);
    assert_eq!(wired_ok.transport_kind, AudioTransportKind::Wired);
    assert!(wired_ok.supports_exclusive);
    assert!(wired_ok.exclusive_unavailable_reason.is_none());

    let wired_no_hog = classify_transport(TransportType::BuiltIn, true, false);
    assert_eq!(wired_no_hog.transport_kind, AudioTransportKind::Wired);
    assert!(!wired_no_hog.supports_exclusive);
    assert!(wired_no_hog.exclusive_unavailable_reason.is_some());
}

#[test]
fn select_physical_format_prefers_non_mixable_integer_and_refuses_resampling() {
    let candidates = vec![
        cand(
            desc(48_000.0, 32, 8, 2, SampleType::Float, false),
            48_000.0,
            48_000.0,
        ),
        cand(
            desc(48_000.0, 24, 6, 2, SampleType::SignedInt, false),
            48_000.0,
            48_000.0,
        ),
        cand(
            desc(48_000.0, 32, 8, 2, SampleType::Float, true),
            48_000.0,
            48_000.0,
        ),
        cand(
            desc(48_000.0, 24, 6, 2, SampleType::SignedInt, true),
            48_000.0,
            48_000.0,
        ),
        cand(
            desc(48_000.0, 32, 8, 2, SampleType::SignedInt, true),
            48_000.0,
            48_000.0,
        ),
    ];
    let src_24 = SourceFormatSpec {
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
    };
    let chosen = select_physical_format(&candidates, src_24).unwrap();
    assert_eq!(chosen.format.sample_type, SampleType::SignedInt);
    assert_eq!(chosen.format.mixability, StreamMixability::NonMixable);
    assert_eq!(chosen.format.bits_per_channel, 24);

    // Lossy prefers higher bit depth within top tier.
    let src_lossy = SourceFormatSpec {
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 16,
        is_lossless: false,
    };
    let chosen_lossy = select_physical_format(&candidates, src_lossy).unwrap();
    assert_eq!(chosen_lossy.format.bits_per_channel, 32);
    assert_eq!(chosen_lossy.format.mixability, StreamMixability::NonMixable);

    // Mismatched sample rate MUST be refused (zero resampling).
    let src_96 = SourceFormatSpec {
        sample_rate: 96_000,
        ..src_24
    };
    assert!(select_physical_format(&candidates, src_96).is_err());

    // >2 channels MUST be refused.
    let src_4ch = SourceFormatSpec {
        channels: 4,
        ..src_24
    };
    assert!(select_physical_format(&candidates, src_4ch).is_err());
}

#[test]
fn select_physical_format_accepts_float32_for_16_24_bit_and_refuses_32_bit_int() {
    let builtin_float_only = vec![cand(
        desc(48_000.0, 32, 8, 2, SampleType::Float, false),
        48_000.0,
        48_000.0,
    )];
    let src_24 = SourceFormatSpec {
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
    };
    let chosen = select_physical_format(&builtin_float_only, src_24).unwrap();
    assert_eq!(chosen.format.sample_type, SampleType::Float);
    assert_eq!(chosen.format.bits_per_channel, 32);

    // Mono duplicates cleanly onto stereo DAC.
    let src_mono = SourceFormatSpec {
        channels: 1,
        bits_per_sample: 16,
        ..src_24
    };
    assert!(select_physical_format(&builtin_float_only, src_mono).is_ok());

    // 32-bit signed integer lossless MUST be refused on float32-only DAC.
    let src_32 = SourceFormatSpec {
        bits_per_sample: 32,
        ..src_24
    };
    assert!(select_physical_format(&builtin_float_only, src_32).is_err());
}

#[test]
fn pack_i16_and_i24_round_trip_bit_exact_across_wire_formats() {
    let i16_samples = [i16::MIN as i32, -12_345, 0, 1, 12_345, i16::MAX as i32];
    let i24_samples = [-8_388_608_i32, -123_456, -1, 0, 1, 8_388_607];
    let mut out = Vec::new();

    // 16-bit -> float32 LE bit-exact
    let f32_fmt = desc(48_000.0, 32, 8, 2, SampleType::Float, false);
    pack_frames_to_interleaved(
        AudioFrames::I32 {
            samples: &i16_samples,
            bits_per_sample: 16,
        },
        2,
        &f32_fmt,
        GainMode::UnityPreserve,
        &mut out,
    )
    .unwrap();
    for (idx, &chunk) in out.as_chunks::<4>().0.iter().enumerate() {
        let f = f32::from_le_bytes(chunk);
        assert_eq!((f64::from(f) * 32_768.0).round() as i32, i16_samples[idx]);
    }

    // 24-bit -> float32 LE bit-exact
    pack_frames_to_interleaved(
        AudioFrames::I32 {
            samples: &i24_samples,
            bits_per_sample: 24,
        },
        2,
        &f32_fmt,
        GainMode::UnityPreserve,
        &mut out,
    )
    .unwrap();
    for (idx, &chunk) in out.as_chunks::<4>().0.iter().enumerate() {
        let f = f32::from_le_bytes(chunk);
        assert_eq!(
            (f64::from(f) * 8_388_608.0).round() as i32,
            i24_samples[idx]
        );
    }

    // 24-bit -> 24-bit packed BE & 24-in-32 high-aligned LE
    let mut be24 = desc(48_000.0, 24, 6, 2, SampleType::SignedInt, true);
    be24.endianness = Endianness::Big;
    pack_frames_to_interleaved(
        AudioFrames::I32 {
            samples: &i24_samples,
            bits_per_sample: 24,
        },
        2,
        &be24,
        GainMode::UnityPreserve,
        &mut out,
    )
    .unwrap();
    for (idx, &chunk) in out.as_chunks::<3>().0.iter().enumerate() {
        let val = i24_le_to_i32([chunk[2], chunk[1], chunk[0]]);
        assert_eq!(val, i24_samples[idx]);
    }

    let mut msb24 = desc(48_000.0, 24, 8, 2, SampleType::SignedInt, true);
    msb24.packing = SamplePacking::HighAligned;
    pack_frames_to_interleaved(
        AudioFrames::I32 {
            samples: &i24_samples,
            bits_per_sample: 24,
        },
        2,
        &msb24,
        GainMode::UnityPreserve,
        &mut out,
    )
    .unwrap();
    for (idx, &chunk) in out.as_chunks::<4>().0.iter().enumerate() {
        let raw = i32::from_le_bytes(chunk);
        assert_eq!(raw & 0xFF, 0, "low 8 padding bits must be zero");
        assert_eq!(raw >> 8, i24_samples[idx]);
    }

    // Mono 24-bit -> Stereo float32 duplicates L == R unchanged
    pack_frames_to_interleaved(
        AudioFrames::I32 {
            samples: &i24_samples[..3],
            bits_per_sample: 24,
        },
        1,
        &f32_fmt,
        GainMode::UnityPreserve,
        &mut out,
    )
    .unwrap();
    for (idx, frame) in out.as_chunks::<8>().0.iter().enumerate() {
        assert_eq!(&frame[0..4], &frame[4..8], "mono L != R at frame {idx}");
    }

    // 32-bit int -> float32 refused in Exclusive, allowed in Shared
    let i32_samples = [i32::MIN, 1_073_741_825, 0, i32::MAX];
    assert!(
        pack_frames_to_interleaved(
            AudioFrames::I32 {
                samples: &i32_samples,
                bits_per_sample: 32,
            },
            2,
            &f32_fmt,
            GainMode::UnityPreserve,
            &mut out,
        )
        .is_err()
    );
    assert!(
        pack_frames_to_interleaved(
            AudioFrames::I32 {
                samples: &i32_samples,
                bits_per_sample: 32,
            },
            2,
            &f32_fmt,
            GainMode::SoftwareShared,
            &mut out,
        )
        .is_ok()
    );
}

#[test]
fn shared_software_gain_preserves_unity_and_ramps_smoothly() {
    assert_eq!(ui_volume_to_linear_gain(0.0), 0.0);
    assert_eq!(ui_volume_to_linear_gain(1.0), 1.0);
    assert!((ui_volume_to_linear_gain(0.5) - 0.25).abs() < 1e-6);

    let f32_fmt = desc(48_000.0, 32, 8, 2, SampleType::Float, false);
    let orig: Vec<u8> = [0.5_f32, -0.25, 0.75, -0.5]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut unity_buf = orig.clone();
    let mut gain = 1.0_f32;
    apply_software_gain_interleaved(&mut unity_buf, &f32_fmt, 8, &mut gain, 1.0);
    assert_eq!(unity_buf, orig);

    let mut mute_buf = orig.clone();
    let mut mute_gain = 0.0_f32;
    apply_software_gain_interleaved(&mut mute_buf, &f32_fmt, 8, &mut mute_gain, 0.0);
    assert!(mute_buf.iter().all(|&b| b == 0));

    let mut ch_l = vec![0_u8; 4 * 4];
    let mut ch_r = vec![0_u8; 4 * 4];
    for (i, dst) in ch_l.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *dst = (0.5_f32 + i as f32 * 0.1).to_le_bytes();
    }
    ch_r.copy_from_slice(&ch_l);
    let mut ramp_gain = 0.0_f32;
    let mut slices: [&mut [u8]; 2] = [&mut ch_l, &mut ch_r];
    apply_software_gain_non_interleaved(&mut slices, 4, &f32_fmt, 4, &mut ramp_gain, 1.0);
    assert!(ramp_gain > 0.0);
    assert_eq!(ch_l, ch_r);
}

#[test]
fn buffer_list_channel_sum_handles_zero_empty_and_truncated_slices() {
    let header_size = offset_of!(cat::AudioBufferList, mBuffers);
    let buf_size = size_of::<cat::AudioBuffer>();
    assert_eq!(buffer_list_channel_sum(&[], header_size), 0);
    assert_eq!(buffer_list_channel_sum(&[1, 0, 0], header_size), 0);
    assert_eq!(
        buffer_list_channel_sum(&vec![0_u8; header_size - 1], header_size),
        0
    );
    assert_eq!(
        buffer_list_channel_sum(&vec![0_u8; header_size], header_size),
        0
    );

    // Header claims 99 buffers, but only 1 full `AudioBuffer` plus trailing partial bytes exist.
    let mut raw = vec![0_u8; header_size + buf_size + 3];
    raw[..4].copy_from_slice(&99_u32.to_ne_bytes());
    let first = cat::AudioBuffer {
        mNumberChannels: 6,
        mDataByteSize: 0,
        mData: std::ptr::null_mut(),
    };
    // SAFETY: `raw` is large enough for `header_size + buf_size` bytes.
    unsafe {
        std::ptr::write_unaligned(raw.as_mut_ptr().add(header_size).cast(), first);
    }
    assert_eq!(buffer_list_channel_sum(&raw, header_size), 6);
}

#[test]
fn buffer_list_channel_sum_sums_multi_stream_and_saturates_u32() {
    let header_size = offset_of!(cat::AudioBufferList, mBuffers);
    let buf_size = size_of::<cat::AudioBuffer>();

    let build = |ch_counts: &[u32]| {
        let mut raw = vec![0_u8; header_size + ch_counts.len() * buf_size];
        raw[..4].copy_from_slice(&(ch_counts.len() as u32).to_ne_bytes());
        for (i, &channels) in ch_counts.iter().enumerate() {
            let entry = cat::AudioBuffer {
                mNumberChannels: channels,
                mDataByteSize: 0,
                mData: std::ptr::null_mut(),
            };
            // SAFETY: `header_size + (i + 1) * buf_size <= raw.len()`.
            unsafe {
                std::ptr::write_unaligned(
                    raw.as_mut_ptr().add(header_size + i * buf_size).cast(),
                    entry,
                );
            }
        }
        raw
    };

    assert_eq!(buffer_list_channel_sum(&build(&[2, 6]), header_size), 8);
    assert_eq!(
        buffer_list_channel_sum(&build(&[u32::MAX, 4]), header_size),
        u32::MAX
    );
}

#[test]
fn property_watch_move_and_drop_without_install_or_after_unregister() {
    let vol_dirty = Arc::new(AtomicBool::new(false));
    let watch = PropertyWatch::new(vol_dirty);
    let handle = std::thread::spawn(move || {
        let mut moved = watch;
        // Incomplete watch always reports dirty so callers fall back to direct validation.
        assert!(moved.take_device_dirty());
        moved.unregister();
        moved.unregister();
        assert!(moved.take_device_dirty());
    });
    handle.join().expect("PropertyWatch thread panicked");
}

#[test]
fn property_listener_guard_unregisters_and_frees_on_closure_panic() {
    // 1. Panic inside `apply()` still calls unregister exactly once while `tx_ptr` is alive.
    let unreg_count = Arc::new(AtomicUsize::new(0));
    let registered_ptr = Arc::new(AtomicUsize::new(0));
    let unreg_matched_and_live = Arc::new(AtomicBool::new(false));
    {
        let unreg_count = unreg_count.clone();
        let registered_ptr = registered_ptr.clone();
        let unreg_matched_and_live = unreg_matched_and_live.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _ = wait_for_property_with_hooks(
                |ptr| {
                    registered_ptr.store(ptr as usize, Ordering::SeqCst);
                    true
                },
                |ptr| {
                    unreg_count.fetch_add(1, Ordering::SeqCst);
                    let expected = registered_ptr.load(Ordering::SeqCst);
                    // SAFETY: `Drop` must invoke unregister BEFORE freeing `tx_ptr`.
                    let tx = unsafe { &*ptr.cast::<Mutex<mpsc::Sender<()>>>() };
                    let send_ok = tx.lock().is_ok_and(|g| g.send(()).is_ok());
                    unreg_matched_and_live
                        .store(ptr as usize == expected && send_ok, Ordering::SeqCst);
                },
                || panic!("simulated apply panic"),
                || true,
                "reject".into(),
                "timeout".into(),
            );
        }));
        assert!(res.is_err());
    }
    assert_eq!(unreg_count.load(Ordering::SeqCst), 1);
    assert!(unreg_matched_and_live.load(Ordering::SeqCst));

    // 2. Panic inside `check()` on the 2nd iteration calls unregister exactly once.
    let unreg_check = Arc::new(AtomicUsize::new(0));
    {
        let unreg_check = unreg_check.clone();
        let mut iter = 0_usize;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _ = wait_for_property_with_hooks(
                |_| true,
                |_| {
                    unreg_check.fetch_add(1, Ordering::SeqCst);
                },
                || 0,
                move || {
                    iter += 1;
                    if iter == 2 {
                        panic!("simulated check panic");
                    }
                    false
                },
                "reject".into(),
                "timeout".into(),
            );
        }));
        assert!(res.is_err());
    }
    assert_eq!(unreg_check.load(Ordering::SeqCst), 1);

    // 3. When register returns false, unregister is NOT called even if `apply()` panics.
    let unreg_not_added = Arc::new(AtomicUsize::new(0));
    {
        let unreg_not_added = unreg_not_added.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _ = wait_for_property_with_hooks(
                |_| false,
                |_| {
                    unreg_not_added.fetch_add(1, Ordering::SeqCst);
                },
                || panic!("apply panic when not registered"),
                || true,
                "reject".into(),
                "timeout".into(),
            );
        }));
        assert!(res.is_err());
    }
    assert_eq!(unreg_not_added.load(Ordering::SeqCst), 0);

    // 4. Normal Ok and Err rejection paths preserve message formatting.
    let ok = wait_for_property_with_hooks(|_| true, |_| {}, || 0, || true, "r".into(), "t".into());
    assert!(ok.is_ok());
    let err = wait_for_property_with_hooks(
        |_| true,
        |_| {},
        || -50,
        || true,
        "Stream rejected".into(),
        "timeout".into(),
    )
    .unwrap_err();
    assert_eq!(err, "Stream rejected (OSStatus -50).");
}

#[test]
fn pack_stereo_to_multichannel_zeros_extra_channels_instead_of_mirroring() {
    let mut out = Vec::new();
    let i16_lr = [16_384_i32, -8_192_i32]; // +0.5, -0.25
    let i24_lr = [4_194_304_i32, -2_097_152_i32]; // +0.5, -0.25
    let f32_lr = [0.5_f32, -0.25_f32];

    for dst_ch in [4_u32, 6, 8] {
        // Float32 LE & BE
        for endianness in [Endianness::Little, Endianness::Big] {
            let mut f32_fmt = desc(48_000.0, 32, 4 * dst_ch, dst_ch, SampleType::Float, false);
            f32_fmt.endianness = endianness;

            for frames in [
                AudioFrames::I32 {
                    samples: &i16_lr,
                    bits_per_sample: 16,
                },
                AudioFrames::I32 {
                    samples: &i24_lr,
                    bits_per_sample: 24,
                },
                AudioFrames::F32 { samples: &f32_lr },
            ] {
                pack_frames_to_interleaved(frames, 2, &f32_fmt, GainMode::SoftwareShared, &mut out)
                    .unwrap();
                assert_eq!(out.len(), 4 * dst_ch as usize);
                let decode_f32 = |ch: usize| {
                    let b: [u8; 4] = out[ch * 4..(ch + 1) * 4].try_into().unwrap();
                    match endianness {
                        Endianness::Little => f32::from_le_bytes(b),
                        Endianness::Big => f32::from_be_bytes(b),
                    }
                };
                assert!((decode_f32(0) - 0.5).abs() < 1e-6);
                assert!((decode_f32(1) - (-0.25)).abs() < 1e-6);
                for ch in 2..dst_ch as usize {
                    assert_eq!(
                        &out[ch * 4..(ch + 1) * 4],
                        &[0_u8; 4],
                        "ch {ch} must be exact zero for {dst_ch}-ch {endianness:?} float"
                    );
                }
            }
        }

        // SignedInt 24-bit packed & 32-bit LE/BE
        for (bits, sample_bytes) in [(24_u32, 3_u32), (32_u32, 4_u32)] {
            for endianness in [Endianness::Little, Endianness::Big] {
                let mut int_fmt = desc(
                    48_000.0,
                    bits,
                    sample_bytes * dst_ch,
                    dst_ch,
                    SampleType::SignedInt,
                    false,
                );
                int_fmt.endianness = endianness;
                for frames in [
                    AudioFrames::I32 {
                        samples: &i24_lr,
                        bits_per_sample: 24,
                    },
                    AudioFrames::F32 { samples: &f32_lr },
                ] {
                    pack_frames_to_interleaved(
                        frames,
                        2,
                        &int_fmt,
                        GainMode::SoftwareShared,
                        &mut out,
                    )
                    .unwrap();
                    let sb = sample_bytes as usize;
                    assert_eq!(out.len(), sb * dst_ch as usize);
                    assert!(out[0..sb].iter().any(|&b| b != 0), "L must be non-zero");
                    assert!(
                        out[sb..2 * sb].iter().any(|&b| b != 0),
                        "R must be non-zero"
                    );
                    for ch in 2..dst_ch as usize {
                        assert!(
                            out[ch * sb..(ch + 1) * sb].iter().all(|&b| b == 0),
                            "ch {ch} must be exact zero for {dst_ch}-ch {bits}-bit {endianness:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn pack_mono_to_multichannel_duplicates_lr_and_zeros_surround() {
    let mut out = Vec::new();
    let i24_mono = [2_097_152_i32, -1_048_576_i32];
    let f32_mono = [0.25_f32, -0.125_f32];

    for dst_ch in [2_u32, 6] {
        let f32_fmt = desc(48_000.0, 32, 4 * dst_ch, dst_ch, SampleType::Float, false);
        for frames in [
            AudioFrames::I32 {
                samples: &i24_mono,
                bits_per_sample: 24,
            },
            AudioFrames::F32 { samples: &f32_mono },
        ] {
            pack_frames_to_interleaved(frames, 1, &f32_fmt, GainMode::SoftwareShared, &mut out)
                .unwrap();
            let stride = 4 * dst_ch as usize;
            assert_eq!(out.len(), 2 * stride);
            for f in 0..2 {
                let frame = &out[f * stride..(f + 1) * stride];
                assert_eq!(&frame[0..4], &frame[4..8], "mono L != R at frame {f}");
                assert!(frame[0..4].iter().any(|&b| b != 0));
                for ch in 2..dst_ch as usize {
                    assert_eq!(
                        &frame[ch * 4..(ch + 1) * 4],
                        &[0_u8; 4],
                        "surround ch {ch} must be zero"
                    );
                }
            }
        }
    }
}

#[test]
fn render_non_interleaved_scales_and_mutes_all_channels_up_to_16ch() {
    for ch_count in [6_usize, 8, 16] {
        let mut fmt = desc(48_000.0, 32, 4, ch_count as u32, SampleType::Float, false);
        fmt.layout = ChannelLayoutMode::NonInterleaved;
        let frames_cap = 32_usize;

        // (a) Shared gain = 0.5 (linear 0.25) attenuates all `ch_count` channels identically.
        let (state, mut producer) = CallbackState::new(fmt, GainMode::SoftwareShared, 256, 0);
        state.gain.store(0.5_f32.to_bits(), Ordering::Release);
        // Start current_gain at 0.25 so steady-state scaling is deterministic across all frames.
        // SAFETY: Callback is not running in this unit test.
        unsafe {
            *state.current_gain.get() = 0.25;
        }
        let mut interleaved = Vec::with_capacity(frames_cap * ch_count * 4);
        for _ in 0..frames_cap {
            for ch in 0..ch_count {
                let val = 0.5_f32 + (ch as f32) * 0.02;
                interleaved.extend_from_slice(&val.to_le_bytes());
            }
        }
        assert_eq!(producer.write(&interleaved), interleaved.len());

        let mut ch_storage: Vec<Vec<u8>> = (0..ch_count)
            .map(|_| vec![0xAA_u8; frames_cap * 4])
            .collect();
        let mut bufs: Vec<cat::AudioBuffer> = ch_storage
            .iter_mut()
            .map(|v| cat::AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: v.len() as u32,
                mData: v.as_mut_ptr().cast::<c_void>(),
            })
            .collect();

        let (cap, played) = render_non_interleaved(&state, &mut bufs);
        assert_eq!(cap, frames_cap, "{ch_count}ch cap mismatch");
        assert_eq!(
            played, frames_cap,
            "{ch_count}ch stalled instead of playing"
        );
        for (ch, storage) in ch_storage.iter().enumerate() {
            let expected = (0.5_f32 + (ch as f32) * 0.02) * 0.25;
            for (f, &chunk) in storage.as_chunks::<4>().0.iter().enumerate() {
                let got = f32::from_le_bytes(chunk);
                assert!(
                    (got - expected).abs() < 1e-5,
                    "{ch_count}ch ch={ch} frame={f}: got {got}, expected {expected}"
                );
            }
        }

        // (b) Mute (`gain = 0.0`, `current_gain = 0.0`) silences EVERY channel including ch 2..N.
        let (mute_state, mut mute_prod) = CallbackState::new(fmt, GainMode::SoftwareShared, 256, 0);
        mute_state.gain.store(0.0_f32.to_bits(), Ordering::Release);
        assert_eq!(mute_prod.write(&interleaved), interleaved.len());
        for storage in &mut ch_storage {
            storage.fill(0x55);
        }
        let mut mute_bufs: Vec<cat::AudioBuffer> = ch_storage
            .iter_mut()
            .map(|v| cat::AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: v.len() as u32,
                mData: v.as_mut_ptr().cast::<c_void>(),
            })
            .collect();
        let (_, mute_played) = render_non_interleaved(&mute_state, &mut mute_bufs);
        assert_eq!(mute_played, frames_cap);
        for (ch, storage) in ch_storage.iter().enumerate() {
            assert!(
                storage.iter().all(|&b| b == 0),
                "{ch_count}ch mute leaked non-zero audio on channel {ch}"
            );
        }
    }
}

#[test]
fn core_audio_sink_rejects_zero_and_oversized_channel_counts() {
    let make_cfg = |channels: u32, bytes_per_frame: u32| CoreAudioSinkConfig {
        device_id: 0,
        stream_id: 0,
        io_format: desc(
            48_000.0,
            32,
            bytes_per_frame,
            channels,
            SampleType::Float,
            false,
        ),
        src_channels: 2,
        gain_mode: GainMode::SoftwareShared,
        period: 256,
        latency: 0,
        callbacks_stopped: Arc::new(AtomicBool::new(true)),
        session_open: Arc::new(AtomicBool::new(true)),
        volume_dirty: Arc::new(AtomicBool::new(false)),
        watch_volume: false,
        lease: None,
    };

    let err_zero = CoreAudioSink::new(make_cfg(0, 0))
        .err()
        .expect("0 channels must be rejected");
    assert!(err_zero.contains("channel count 0"), "got: {err_zero}");

    let too_many = (MAX_HAL_CHANNELS + 1) as u32;
    let err_over = CoreAudioSink::new(make_cfg(too_many, too_many * 4))
        .err()
        .expect(">MAX_HAL_CHANNELS must be rejected");
    assert!(
        err_over.contains(&format!("channel count {too_many}")),
        "got: {err_over}"
    );
}

#[test]
fn scale_signed_int_zero_bit_depth_does_not_panic() {
    let mut bad_fmt = desc(48_000.0, 0, 8, 2, SampleType::SignedInt, false);
    bad_fmt.packing = SamplePacking::LowAligned;
    let mut buf = [0x12_u8, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
    let original = buf;
    let mut current_gain = 0.5_f32;
    apply_software_gain_interleaved(&mut buf, &bad_fmt, 8, &mut current_gain, 0.5);
    assert_eq!(buf, original);
}

#[test]
fn asbd_to_pcm_desc_maps_packing_endianness_interleaving_and_mixability() {
    let make_asbd = |flags: u32, bits: u32, bpf: u32| cat::AudioStreamBasicDescription {
        mSampleRate: 96_000.0,
        mFormatID: cat::kAudioFormatLinearPCM,
        mFormatFlags: flags,
        mBytesPerPacket: bpf,
        mFramesPerPacket: 1,
        mBytesPerFrame: bpf,
        mChannelsPerFrame: 2,
        mBitsPerChannel: bits,
        mReserved: 0,
    };

    // Packed takes precedence over AlignedHigh when both flags are set.
    let packed_and_high = asbd_to_pcm_desc(&make_asbd(
        cat::kAudioFormatFlagIsSignedInteger
            | cat::kAudioFormatFlagIsPacked
            | cat::kAudioFormatFlagIsAlignedHigh
            | cat::kAudioFormatFlagIsBigEndian
            | cat::kAudioFormatFlagIsNonInterleaved
            | cat::kAudioFormatFlagIsNonMixable,
        24,
        4,
    ))
    .unwrap();
    assert_eq!(packed_and_high.sample_type, SampleType::SignedInt);
    assert_eq!(packed_and_high.packing, SamplePacking::Packed);
    assert_eq!(packed_and_high.endianness, Endianness::Big);
    assert_eq!(packed_and_high.layout, ChannelLayoutMode::NonInterleaved);
    assert_eq!(packed_and_high.mixability, StreamMixability::NonMixable);
    assert_eq!(
        pcm_desc_to_dto(0, &packed_and_high).alignment,
        PcmAlignment::Packed
    );

    // Unpacked + AlignedHigh -> HighAligned / Msb.
    let high_aligned = asbd_to_pcm_desc(&make_asbd(
        cat::kAudioFormatFlagIsSignedInteger | cat::kAudioFormatFlagIsAlignedHigh,
        24,
        8,
    ))
    .unwrap();
    assert_eq!(high_aligned.packing, SamplePacking::HighAligned);
    assert_eq!(high_aligned.endianness, Endianness::Little);
    assert_eq!(high_aligned.layout, ChannelLayoutMode::Interleaved);
    assert_eq!(high_aligned.mixability, StreamMixability::Mixable);
    assert_eq!(
        pcm_desc_to_dto(0, &high_aligned).alignment,
        PcmAlignment::Msb
    );

    // Unpacked without AlignedHigh -> LowAligned / Lsb.
    let low_aligned =
        asbd_to_pcm_desc(&make_asbd(cat::kAudioFormatFlagIsSignedInteger, 24, 8)).unwrap();
    assert_eq!(low_aligned.packing, SamplePacking::LowAligned);
    assert_eq!(
        pcm_desc_to_dto(0, &low_aligned).alignment,
        PcmAlignment::Lsb
    );
}

#[test]
fn disconnect_status_helpers_classify_hal_teardown_codes() {
    let bad_obj = ca::kAudioHardwareBadObjectError;
    let bad_dev = ca::kAudioHardwareBadDeviceError;
    let not_running = ca::kAudioHardwareNotRunningError;
    let unknown_prop = ca::kAudioHardwareUnknownPropertyError;

    assert!(is_device_gone(bad_obj));
    assert!(is_device_gone(bad_dev));
    assert!(!is_device_gone(not_running));
    assert!(!is_device_gone(0));
    assert!(!is_device_gone(unknown_prop));

    assert!(is_device_gone_or_stopped(bad_obj));
    assert!(is_device_gone_or_stopped(bad_dev));
    assert!(is_device_gone_or_stopped(not_running));
    assert!(!is_device_gone_or_stopped(0));
    assert!(!is_device_gone_or_stopped(unknown_prop));
}

#[test]
fn effective_default_recovers_hogged_default_device_when_coreaudio_reports_zero() {
    let my_pid = 4242;
    let speakers = 123_u32;
    let teams_virtual = 105_u32;
    let usb_dac = 200_u32;

    // Normal unhogged default reported by Core Audio.
    assert_eq!(
        pick_effective_default(
            Some(speakers),
            &[(speakers, Some(-1)), (teams_virtual, Some(-1))],
            my_pid,
        ),
        Some(speakers),
    );

    // Core Audio sets default=0 (None) when suonelo holds hog mode on MacBook Speakers.
    assert_eq!(
        pick_effective_default(
            None,
            &[(teams_virtual, Some(-1)), (speakers, Some(my_pid))],
            my_pid,
        ),
        Some(speakers),
    );

    // Holding hog mode on a pinned USB DAC must not steal default when speakers are reported.
    assert_eq!(
        pick_effective_default(
            Some(speakers),
            &[(speakers, Some(-1)), (usb_dac, Some(my_pid))],
            my_pid,
        ),
        Some(speakers),
    );

    // Another process hogging the single default output when Core Audio reports 0.
    assert_eq!(
        pick_effective_default(
            None,
            &[(speakers, Some(9999)), (teams_virtual, Some(-1))],
            my_pid,
        ),
        Some(speakers),
    );

    // Ambiguous external hogs do not guess a default.
    assert_eq!(
        pick_effective_default(
            None,
            &[(speakers, Some(9999)), (usb_dac, Some(8888))],
            my_pid,
        ),
        None,
    );
}
