use super::cat;
use crate::player::blocks::{ByteRingConsumer, ByteRingProducer, byte_ring};
use crate::player::control::ControlSignal;
use crate::player::output::measurement::ContentTimeline;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, PcmTarget, load_volume};
use objc2_audio_toolbox as at;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub(super) struct CallbackState {
    pub(super) consumer: UnsafeCell<ByteRingConsumer>,
    pub(super) ring_stride: usize,
    pub(super) channels: usize,
    pub(super) target: PcmTarget,
    pub(super) preserve: bool,
    pub(super) max_frames: usize,
    pub(super) period: u32,
    pub(super) latency: u32,
    pub(super) scratch: UnsafeCell<Vec<f32>>,
    pub(super) processor: UnsafeCell<RenderProcessor>,
    pub(super) timeline: UnsafeCell<ContentTimeline>,
    pub(super) gain: Arc<AtomicU32>,
    pub(super) control: Option<Arc<ControlSignal>>,
    pub(super) submitted: AtomicU64,
    pub(super) presented: AtomicU64,
    pub(super) device_position: AtomicU64,
    pub(super) underruns: AtomicU64,
    pub(super) active: AtomicBool,
    pub(super) fault: AtomicBool,
    pub(super) property_dirty: AtomicBool,
    pub(super) fade_out: AtomicBool,
    pub(super) faded_at: AtomicU64,
}

// SAFETY: `CallbackState` owns the SPSC consumer and render-thread-only scratch/processor/timeline;
// CoreAudio invokes the render callback serially while running, and owner accesses them only while stopped.
unsafe impl Send for CallbackState {}
// SAFETY: Shared atomics coordinate owner/callback reads, and mutable state is exclusively owned by
// the single active CoreAudio callback thread while callbacks are running.
unsafe impl Sync for CallbackState {}

impl CallbackState {
    pub(super) fn new(
        rate: u32,
        channels: u16,
        target: PcmTarget,
        preserve: bool,
        period: u32,
        max_frames: u32,
        latency: u32,
    ) -> (Self, ByteRingProducer) {
        let channels = usize::from(channels);
        let samples = max_frames as usize * channels;
        let ring_stride = channels
            * if preserve {
                target.bytes_per_sample()
            } else {
                4
            };
        let (producer, consumer) = byte_ring((period as usize).saturating_mul(2), ring_stride);
        let mut processor = RenderProcessor::new(rate, samples, target != PcmTarget::F32Le);
        if !preserve {
            processor.discontinuity();
        }
        let state = Self {
            consumer: UnsafeCell::new(consumer),
            ring_stride,
            channels,
            target,
            preserve,
            max_frames: max_frames as usize,
            period,
            latency,
            scratch: UnsafeCell::new(vec![0.0; samples]),
            processor: UnsafeCell::new(processor),
            timeline: UnsafeCell::new(ContentTimeline::new(
                ((latency / period.max(1)) as usize).saturating_add(8),
            )),
            gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            control: None,
            submitted: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            device_position: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            active: AtomicBool::new(false),
            fault: AtomicBool::new(false),
            property_dirty: AtomicBool::new(false),
            fade_out: AtomicBool::new(false),
            faded_at: AtomicU64::new(u64::MAX),
        };
        (state, producer)
    }
}

/// # Safety
/// `context` must be a valid non-null `*mut CallbackState` owned by the live `CoreAudioSink`,
/// `flags` must point to valid `AudioUnitRenderActionFlags`, and `data` must point to a valid
/// CoreAudio `AudioBufferList` (or null).
pub(super) unsafe extern "C-unwind" fn render_cb(
    context: NonNull<c_void>,
    flags: NonNull<at::AudioUnitRenderActionFlags>,
    _: NonNull<cat::AudioTimeStamp>,
    _: u32,
    frames: u32,
    data: *mut cat::AudioBufferList,
) -> i32 {
    // SAFETY: `context` points to a live `CallbackState` kept valid until AudioUnit disposal completes.
    let state = unsafe { &*context.cast::<CallbackState>().as_ptr() };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        render_cb_inner(state, flags, frames, data)
    })) {
        Ok(status) => status,
        Err(_) => {
            state.fault.store(true, Ordering::Release);
            -50
        }
    }
}

fn render_cb_inner(
    state: &CallbackState,
    flags: NonNull<at::AudioUnitRenderActionFlags>,
    frames: u32,
    data: *mut cat::AudioBufferList,
) -> i32 {
    // SAFETY: CoreAudio passes a valid `AudioBufferList` pointer or null for `data`.
    let Some(list) = (unsafe { data.as_mut() }) else {
        return 0;
    };
    if list.mNumberBuffers != 1 || list.mBuffers[0].mData.is_null() {
        state.fault.store(true, Ordering::Release);
        return -50;
    }
    // SAFETY: `mBuffers[0].mData` is non-null with `mDataByteSize` writable bytes from CoreAudio.
    let output = unsafe {
        std::slice::from_raw_parts_mut(
            list.mBuffers[0].mData.cast::<u8>(),
            list.mBuffers[0].mDataByteSize as usize,
        )
    };
    let stride = state.channels * state.target.bytes_per_sample();
    if frames as usize > state.max_frames || output.len() < frames as usize * stride {
        output.fill(0);
        state.fault.store(true, Ordering::Release);
        return -50;
    }
    let count = if state.preserve {
        // SAFETY: Only the active callback accesses `consumer` while running.
        let consumer = unsafe { &mut *state.consumer.get() };
        consumer.read(&mut output[..frames as usize * stride]) / stride
    } else {
        render_processed(state, output, frames, stride)
    };
    output[count * stride..].fill(0);
    if count == 0 {
        // SAFETY: `flags` is a non-null CoreAudio out-parameter.
        unsafe {
            *flags.as_ptr() |= at::AudioUnitRenderActionFlags::UnitRenderAction_OutputIsSilence;
        }
    }
    record_callback_timeline(state, frames, count);
    0
}

fn render_processed(state: &CallbackState, output: &mut [u8], frames: u32, stride: usize) -> usize {
    // SAFETY: `consumer`, `scratch`, and `processor` are accessed exclusively by this callback while running.
    let (consumer, scratch, processor) = unsafe {
        (
            &mut *state.consumer.get(),
            &mut *state.scratch.get(),
            &mut *state.processor.get(),
        )
    };
    // SAFETY: `scratch` has `max_frames * channels` f32 elements (`>= frames * channels`), 4 bytes each.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            scratch.as_mut_ptr().cast::<u8>(),
            frames as usize * state.channels * 4,
        )
    };
    let count = consumer.read(bytes) / (state.channels * 4);
    processor.pack(
        &mut output[..count * stride],
        AudioFrames::F32 {
            samples: &scratch[..count * state.channels],
        },
        state.channels,
        state.target,
        if state.fade_out.load(Ordering::Acquire) {
            0.0
        } else {
            load_volume(&state.gain)
        },
    );
    if state.fade_out.load(Ordering::Relaxed) && (count == 0 || processor.silent()) {
        let target_pos = state
            .device_position
            .load(Ordering::Relaxed)
            .saturating_add(u64::from(frames))
            .saturating_add(u64::from(state.latency));
        let _ = state.faded_at.compare_exchange(
            u64::MAX,
            target_pos,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
    count
}

fn record_callback_timeline(state: &CallbackState, frames: u32, count: usize) {
    if count < frames as usize && state.active.load(Ordering::Acquire) {
        state.underruns.fetch_add(1, Ordering::Relaxed);
    }
    let position = state.device_position.load(Ordering::Relaxed);
    // SAFETY: `timeline` is accessed exclusively by this callback while running.
    let timeline = unsafe { &mut *state.timeline.get() };
    if !timeline.submit(
        position,
        position.saturating_add(u64::from(state.latency)),
        count as u64,
    ) {
        state.fault.store(true, Ordering::Release);
    }
    state
        .presented
        .store(timeline.presented(position), Ordering::Release);
    state.device_position.store(
        position.saturating_add(u64::from(frames)),
        Ordering::Release,
    );
    if let Some(control) = &state.control {
        control.signal_render();
    }
}
