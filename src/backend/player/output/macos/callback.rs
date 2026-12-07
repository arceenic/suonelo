use super::cat;
use crate::player::control::ControlSignal;
use crate::player::output::measurement::ContentTimeline;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, PcmTarget, load_volume};
use objc2_audio_toolbox as at;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::{NonNull, copy_nonoverlapping};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub(super) struct Ring {
    pub(super) bytes: Box<[UnsafeCell<u8>]>,
    pub(super) capacity: usize,
    pub(super) stride: usize,
    pub(super) head: AtomicUsize,
    pub(super) tail: AtomicUsize,
}
unsafe impl Sync for Ring {}
impl Ring {
    fn new(frames: usize, stride: usize) -> Self {
        Self {
            bytes: (0..frames * stride).map(|_| UnsafeCell::new(0)).collect(),
            capacity: frames * stride,
            stride,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }
    pub(super) fn transfer(&self, slice: &mut [u8], writing: bool) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        let used = tail.wrapping_sub(head);
        let available = if writing { self.capacity - used } else { used };
        let count = available.min(slice.len()) / self.stride * self.stride;
        let offset = (if writing { tail } else { head }) % self.capacity;
        let first = count.min(self.capacity - offset);
        let pointer = self.bytes.as_ptr().cast::<u8>().cast_mut();
        unsafe {
            if writing {
                copy_nonoverlapping(slice.as_ptr(), pointer.add(offset), first);
                copy_nonoverlapping(slice.as_ptr().add(first), pointer, count - first);
            } else {
                copy_nonoverlapping(pointer.add(offset), slice.as_mut_ptr(), first);
                copy_nonoverlapping(pointer, slice.as_mut_ptr().add(first), count - first);
            }
        }
        if writing {
            self.tail.store(tail.wrapping_add(count), Ordering::Release);
        } else {
            self.head.store(head.wrapping_add(count), Ordering::Release);
        }
        count
    }
    pub(super) fn clear(&self) {
        self.head.store(0, Ordering::Release);
        self.tail.store(0, Ordering::Release);
    }
}

pub(super) struct CallbackState {
    pub(super) ring: Ring,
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
    pub(super) fade_out: AtomicBool,
    pub(super) faded_at: AtomicU64,
}
unsafe impl Send for CallbackState {}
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
    ) -> Self {
        let channels = usize::from(channels);
        let samples = max_frames as usize * channels;
        let mut processor = RenderProcessor::new(rate, samples, target != PcmTarget::F32Le);
        if !preserve {
            processor.discontinuity();
        }
        Self {
            ring: Ring::new(
                period as usize * 2,
                channels
                    * if preserve {
                        target.bytes_per_sample()
                    } else {
                        4
                    },
            ),
            channels,
            target,
            preserve,
            max_frames: max_frames as usize,
            period,
            latency,
            scratch: UnsafeCell::new(vec![0.0; samples]),
            processor: UnsafeCell::new(processor),
            timeline: UnsafeCell::new(ContentTimeline::new((latency / period + 8) as usize)),
            gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            control: None,
            submitted: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            device_position: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            active: AtomicBool::new(false),
            fault: AtomicBool::new(false),
            fade_out: AtomicBool::new(false),
            faded_at: AtomicU64::new(u64::MAX),
        }
    }
}

pub(super) unsafe extern "C-unwind" fn render_cb(
    context: NonNull<c_void>,
    flags: NonNull<at::AudioUnitRenderActionFlags>,
    _: NonNull<cat::AudioTimeStamp>,
    _: u32,
    frames: u32,
    data: *mut cat::AudioBufferList,
) -> i32 {
    let state = unsafe { &*context.cast::<CallbackState>().as_ptr() };
    let Some(list) = (unsafe { data.as_mut() }) else {
        return 0;
    };
    if list.mNumberBuffers != 1 || list.mBuffers[0].mData.is_null() {
        state.fault.store(true, Ordering::Release);
        return -50;
    }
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
        state
            .ring
            .transfer(&mut output[..frames as usize * stride], false)
            / stride
    } else {
        let scratch = unsafe { &mut *state.scratch.get() };
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                scratch.as_mut_ptr().cast::<u8>(),
                frames as usize * state.channels * 4,
            )
        };
        let count = state.ring.transfer(bytes, false) / (state.channels * 4);
        let processor = unsafe { &mut *state.processor.get() };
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
            state
                .faded_at
                .compare_exchange(
                    u64::MAX,
                    state.device_position.load(Ordering::Relaxed)
                        + u64::from(frames)
                        + u64::from(state.latency),
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .ok();
        }
        count
    };
    output[count * stride..].fill(0);
    if count == 0 {
        unsafe {
            *flags.as_ptr() |= at::AudioUnitRenderActionFlags::UnitRenderAction_OutputIsSilence;
        }
    }
    if count < frames as usize && state.active.load(Ordering::Acquire) {
        state.underruns.fetch_add(1, Ordering::Relaxed);
    }
    let position = state.device_position.load(Ordering::Relaxed);
    let timeline = unsafe { &mut *state.timeline.get() };
    if !timeline.submit(position, position + u64::from(state.latency), count as u64) {
        state.fault.store(true, Ordering::Release);
    }
    state
        .presented
        .store(timeline.presented(position), Ordering::Release);
    state
        .device_position
        .store(position + u64::from(frames), Ordering::Release);
    if let Some(control) = &state.control {
        control.signal_render();
    }
    0
}
