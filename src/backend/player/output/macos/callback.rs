use super::format::{ChannelLayoutMode, PcmFormatDesc};
use super::pack::{
    GainMode, apply_software_gain_interleaved, apply_software_gain_non_interleaved,
    ui_volume_to_linear_gain,
};
use crate::player::blocks::{ByteRingConsumer, ByteRingProducer, byte_ring};
use crate::player::control::ControlSignal;
use crate::player::output::load_volume;
use crate::player::output::measurement::ContentTimeline;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Maximum HAL channel count supported on the stack inside the real-time render callback
/// (matches `output/processing.rs::MAX_TRACKED_CHANNELS`).
pub(super) const MAX_HAL_CHANNELS: usize = 32;
/// Maximum interleaved frame size in bytes (up to 64-bit samples across `MAX_HAL_CHANNELS`).
pub(super) const MAX_HAL_FRAME_BYTES: usize = MAX_HAL_CHANNELS * 8;

pub(super) struct CallbackState {
    pub consumer: UnsafeCell<ByteRingConsumer>,
    pub io_format: PcmFormatDesc,
    pub interleaved_bpf: usize,
    pub gain_mode: GainMode,
    pub period: u32,
    pub latency: u32,
    pub timeline: UnsafeCell<ContentTimeline>,
    pub current_gain: UnsafeCell<f32>,
    pub gain: Arc<AtomicU32>,
    pub control: Option<Arc<ControlSignal>>,
    pub submitted: AtomicU64,
    pub presented: AtomicU64,
    pub device_position: AtomicU64,
    pub underruns: AtomicU64,
    pub active: AtomicBool,
    pub paused: AtomicBool,
    pub stop_requested: AtomicBool,
    pub fault: AtomicBool,
    pub fade_out: AtomicBool,
    pub faded_at: AtomicU64,
}

// SAFETY: `CallbackState` owns the SPSC consumer and render-thread-only `timeline`/`current_gain`;
// Core Audio invokes the IOProc serially while running, and the owner touches them only when stopped.
unsafe impl Send for CallbackState {}
// SAFETY: Shared atomics synchronize owner/callback reads, and mutable state is exclusively owned
// by the single active Core Audio IOProc callback thread while callbacks are running.
unsafe impl Sync for CallbackState {}

impl CallbackState {
    pub(super) fn new(
        io_format: PcmFormatDesc,
        gain_mode: GainMode,
        period: u32,
        latency: u32,
    ) -> (Self, ByteRingProducer) {
        let interleaved_bpf = io_format.interleaved_bytes_per_frame().max(1);
        let ring_frames = (period as usize).saturating_mul(8).clamp(8_192, 32_768);
        let (producer, consumer) = byte_ring(ring_frames, interleaved_bpf);
        let timeline_cap = ((latency / period.max(1)) as usize)
            .saturating_add(ring_frames / period.max(1) as usize)
            .saturating_add(64);
        let state = Self {
            consumer: UnsafeCell::new(consumer),
            io_format,
            interleaved_bpf,
            gain_mode,
            period,
            latency,
            timeline: UnsafeCell::new(ContentTimeline::new(timeline_cap)),
            current_gain: UnsafeCell::new(match gain_mode {
                GainMode::UnityPreserve => 1.0,
                GainMode::SoftwareShared => 0.0,
            }),
            gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            control: None,
            submitted: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            device_position: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            active: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            fault: AtomicBool::new(false),
            fade_out: AtomicBool::new(false),
            faded_at: AtomicU64::new(u64::MAX),
        };
        (state, producer)
    }
}

/// Core Audio real-time HAL IOProc callback.
///
/// Strict real-time rules: zero heap allocations, zero locks, zero Core Audio property calls.
///
/// # Safety
/// `in_client_data` must either be null or point to a live `CallbackState` kept valid until
/// `AudioDeviceStop` and `AudioDeviceDestroyIOProcID` have returned successfully.
pub(super) unsafe extern "C-unwind" fn hal_io_proc(
    _in_device: ca::AudioObjectID,
    _in_now: NonNull<cat::AudioTimeStamp>,
    _in_input_data: NonNull<cat::AudioBufferList>,
    _in_input_time: NonNull<cat::AudioTimeStamp>,
    mut out_output_data: NonNull<cat::AudioBufferList>,
    _in_output_time: NonNull<cat::AudioTimeStamp>,
    in_client_data: *mut c_void,
) -> i32 {
    if in_client_data.is_null() {
        return 0;
    }
    // SAFETY: `in_client_data` points to `CallbackState` kept valid until IOProc destruction.
    let state = unsafe { &*in_client_data.cast::<CallbackState>() };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Core Audio passes a valid mutable `AudioBufferList` pointer for the output buffers.
        let abl = unsafe { out_output_data.as_mut() };
        render_hal_buffers(state, abl);
    }));
    if res.is_err() {
        state.fault.store(true, Ordering::Release);
    }
    0
}

fn zero_buffers(buffers: &mut [cat::AudioBuffer]) {
    for b in buffers.iter_mut() {
        if !b.mData.is_null() && b.mDataByteSize > 0 {
            // SAFETY: Core Audio guarantees `mData` is writable for `mDataByteSize` bytes.
            unsafe {
                std::ptr::write_bytes(b.mData.cast::<u8>(), 0, b.mDataByteSize as usize);
            }
        }
    }
}

fn render_hal_buffers(state: &CallbackState, abl: &mut cat::AudioBufferList) {
    let n_bufs = abl.mNumberBuffers as usize;
    if n_bufs == 0 {
        return;
    }
    // SAFETY: `AudioBufferList` has `mNumberBuffers` contiguous `AudioBuffer` descriptors.
    let buffers = unsafe { std::slice::from_raw_parts_mut(abl.mBuffers.as_mut_ptr(), n_bufs) };

    if state.stop_requested.load(Ordering::Acquire) || state.paused.load(Ordering::Acquire) {
        zero_buffers(buffers);
        return;
    }

    let (frames_cap, frames_played) = match state.io_format.layout {
        ChannelLayoutMode::Interleaved => render_interleaved(state, &mut buffers[0]),
        ChannelLayoutMode::NonInterleaved => render_non_interleaved(state, buffers),
    };

    if frames_cap > 0 {
        record_timeline(state, frames_cap, frames_played);
    }
}

fn target_shared_gain(state: &CallbackState) -> f32 {
    if state.fade_out.load(Ordering::Acquire) {
        0.0
    } else {
        ui_volume_to_linear_gain(load_volume(&state.gain))
    }
}

fn mark_fade_complete_if_silent(state: &CallbackState, frames_cap: usize, frames_played: usize) {
    if state.gain_mode == GainMode::UnityPreserve || !state.fade_out.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: `current_gain` is exclusively accessed by this active IOProc callback.
    let current = unsafe { *state.current_gain.get() };
    if frames_played == 0 || current <= 1e-6 {
        let target_pos = state
            .device_position
            .load(Ordering::Relaxed)
            .saturating_add(frames_cap as u64)
            .saturating_add(u64::from(state.latency));
        let _ = state.faded_at.compare_exchange(
            u64::MAX,
            target_pos,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
}

fn render_interleaved(state: &CallbackState, buf: &mut cat::AudioBuffer) -> (usize, usize) {
    if buf.mData.is_null() || buf.mDataByteSize == 0 || state.interleaved_bpf == 0 {
        return (0, 0);
    }
    let cap = buf.mDataByteSize as usize;
    let bpf = state.interleaved_bpf;
    let frames_cap = cap / bpf;
    // SAFETY: Core Audio guarantees `mData` is writable for `cap` bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(buf.mData.cast::<u8>(), cap) };

    // SAFETY: Only the active IOProc callback accesses `consumer` while running.
    let consumer = unsafe { &mut *state.consumer.get() };
    let filled = consumer.read(&mut out[..frames_cap * bpf]);
    let frames_played = filled / bpf;

    // Shared mode ONLY: smooth real-time software gain.
    // Exclusive mode (`GainMode::UnityPreserve`) NEVER touches sample bytes (bit-perfect passthrough).
    if state.gain_mode == GainMode::SoftwareShared && filled > 0 {
        // SAFETY: `current_gain` is exclusively accessed by this active IOProc callback.
        let cur_gain = unsafe { &mut *state.current_gain.get() };
        let target = target_shared_gain(state);
        apply_software_gain_interleaved(
            &mut out[..filled],
            &state.io_format,
            bpf,
            cur_gain,
            target,
        );
    }
    if filled < cap {
        out[filled..cap].fill(0);
    }
    mark_fade_complete_if_silent(state, frames_cap, frames_played);
    (frames_cap, frames_played)
}

pub(super) fn render_non_interleaved(
    state: &CallbackState,
    buffers: &mut [cat::AudioBuffer],
) -> (usize, usize) {
    let ch_count = (state.io_format.channels as usize).min(buffers.len());
    let sample_bytes = state.io_format.sample_bytes();
    let bpf = sample_bytes.saturating_mul(ch_count);
    if ch_count == 0
        || ch_count > MAX_HAL_CHANNELS
        || sample_bytes == 0
        || bpf == 0
        || bpf > MAX_HAL_FRAME_BYTES
        || buffers[0].mData.is_null()
    {
        zero_buffers(buffers);
        return (0, 0);
    }
    let frames_cap = (buffers[0].mDataByteSize as usize) / sample_bytes;
    let mut frame_buf = [0_u8; MAX_HAL_FRAME_BYTES];
    let mut written = 0_usize;

    // SAFETY: Only the active IOProc callback accesses `consumer` while running.
    let consumer = unsafe { &mut *state.consumer.get() };
    for f in 0..frames_cap {
        if consumer.read(&mut frame_buf[..bpf]) < bpf {
            break;
        }
        for (ch, buf) in buffers.iter_mut().enumerate().take(ch_count) {
            if !buf.mData.is_null() && (f + 1) * sample_bytes <= buf.mDataByteSize as usize {
                // SAFETY: Bounds checked against `mDataByteSize` and `frame_buf` (`bpf <= MAX_HAL_FRAME_BYTES`).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        frame_buf.as_ptr().add(ch * sample_bytes),
                        buf.mData.cast::<u8>().add(f * sample_bytes),
                        sample_bytes,
                    );
                }
            }
        }
        written += 1;
    }

    if state.gain_mode == GainMode::SoftwareShared && written > 0 {
        scale_non_interleaved_buffers(state, buffers, ch_count, written, sample_bytes);
    }

    if written < frames_cap {
        zero_non_interleaved_tail(buffers, ch_count, written, frames_cap, sample_bytes);
    }
    if ch_count < buffers.len() {
        zero_buffers(&mut buffers[ch_count..]);
    }
    mark_fade_complete_if_silent(state, frames_cap, written);
    (frames_cap, written)
}

fn scale_non_interleaved_buffers(
    state: &CallbackState,
    buffers: &mut [cat::AudioBuffer],
    ch_count: usize,
    written: usize,
    sample_bytes: usize,
) {
    let target = target_shared_gain(state);
    // SAFETY: `current_gain` is exclusively accessed by this active IOProc callback.
    let cur_gain = unsafe { &mut *state.current_gain.get() };
    let mut ch_slices: [&mut [u8]; MAX_HAL_CHANNELS] = std::array::from_fn(|_| &mut [][..]);
    let mut valid_ch = 0_usize;
    for buf in buffers.iter_mut().take(ch_count) {
        if !buf.mData.is_null() {
            let bytes = (written * sample_bytes).min(buf.mDataByteSize as usize);
            // SAFETY: Core Audio owns `mData` for `mDataByteSize` bytes, non-overlapping per channel.
            ch_slices[valid_ch] =
                unsafe { std::slice::from_raw_parts_mut(buf.mData.cast::<u8>(), bytes) };
            valid_ch += 1;
        }
    }
    if valid_ch > 0 {
        apply_software_gain_non_interleaved(
            &mut ch_slices[..valid_ch],
            written,
            &state.io_format,
            sample_bytes,
            cur_gain,
            target,
        );
    }
}

fn zero_non_interleaved_tail(
    buffers: &mut [cat::AudioBuffer],
    ch_count: usize,
    written: usize,
    frames_cap: usize,
    sample_bytes: usize,
) {
    let rem = (frames_cap - written) * sample_bytes;
    for buf in buffers.iter_mut().take(ch_count) {
        if !buf.mData.is_null() && written * sample_bytes + rem <= buf.mDataByteSize as usize {
            // SAFETY: Remaining tail `[written * sample_bytes .. frames_cap * sample_bytes]` is in-bounds.
            unsafe {
                std::ptr::write_bytes(buf.mData.cast::<u8>().add(written * sample_bytes), 0, rem);
            }
        }
    }
}

fn record_timeline(state: &CallbackState, frames_cap: usize, frames_played: usize) {
    if frames_played < frames_cap && state.active.load(Ordering::Acquire) {
        state.underruns.fetch_add(1, Ordering::Relaxed);
    }
    let position = state.device_position.load(Ordering::Relaxed);
    let next_position = position.saturating_add(frames_cap as u64);
    // SAFETY: `timeline` is accessed exclusively by this active IOProc callback.
    let timeline = unsafe { &mut *state.timeline.get() };
    if !timeline.submit(
        next_position,
        position.saturating_add(u64::from(state.latency)),
        frames_played as u64,
    ) {
        state.fault.store(true, Ordering::Release);
    }
    state
        .presented
        .store(timeline.presented(next_position), Ordering::Release);
    state
        .device_position
        .store(next_position, Ordering::Release);
    if let Some(control) = &state.control {
        control.signal_render();
    }
}
