use super::{PcmTarget, wa};
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, GainPolicy, load_volume, write_pcm_bytes};
use std::sync::atomic::AtomicU32;
use windows::Win32::Foundation::{CloseHandle, HANDLE};

pub(in super::super) enum SinkMode {
    Shared { event: HANDLE },
    ExclusiveEvent { event: HANDLE },
    ExclusivePull,
}

impl Drop for SinkMode {
    fn drop(&mut self) {
        if let Self::Shared { event } | Self::ExclusiveEvent { event } = self {
            // SAFETY: `event` was created by `CreateEventW` and is owned uniquely by `SinkMode`.
            unsafe {
                let _ = CloseHandle(*event);
            }
        }
    }
}

/// RAII guard for an acquired WASAPI `IAudioRenderClient::GetBuffer` span.
pub(super) struct RenderBuffer<'a> {
    render: &'a wa::IAudioRenderClient,
    frames: u32,
    bytes: &'a mut [u8],
    released: bool,
}

impl<'a> RenderBuffer<'a> {
    pub(super) fn acquire(
        render: &'a wa::IAudioRenderClient,
        frames: u32,
        stride: usize,
    ) -> Result<Self, String> {
        if frames == 0 {
            return Err("WASAPI render buffer acquisition requested zero frames.".into());
        }
        let len = usize::try_from(frames)
            .ok()
            .and_then(|f| f.checked_mul(stride))
            .ok_or_else(|| "WASAPI render buffer byte size overflow.".to_string())?;
        // SAFETY: `frames > 0` and `render` is an initialized `IAudioRenderClient`.
        let ptr = unsafe { render.GetBuffer(frames) }.map_err(|e| e.to_string())?;
        if ptr.is_null() {
            return Err("WASAPI GetBuffer returned a null pointer.".into());
        }
        // SAFETY: `GetBuffer(frames)` guarantees `ptr` is non-null and writable for `frames * stride`
        // bytes until `ReleaseBuffer` is called.
        let bytes = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        Ok(Self {
            render,
            frames,
            bytes,
            released: false,
        })
    }

    pub(super) fn slice_mut(&mut self) -> &mut [u8] {
        self.bytes
    }

    pub(super) fn release(mut self) -> Result<(), String> {
        self.released = true;
        // SAFETY: `self.bytes` borrow is released and `self.frames` matches the acquired span.
        unsafe { self.render.ReleaseBuffer(self.frames, 0) }.map_err(|e| e.to_string())
    }
}

impl Drop for RenderBuffer<'_> {
    fn drop(&mut self) {
        if !self.released {
            // SAFETY: Release with 0 frames if an early return or panic aborted before `release()`.
            unsafe {
                let _ = self.render.ReleaseBuffer(0, 0);
            }
        }
    }
}

pub(super) struct PackSpan {
    pub preserve: bool,
    pub has_hw_volume: bool,
    pub channels: u16,
    pub target: PcmTarget,
}

pub(super) fn pack_pcm_span(
    span: PackSpan,
    processor: &mut RenderProcessor,
    destination: &mut [u8],
    frames: AudioFrames<'_>,
    volume: &AtomicU32,
) {
    let channels = usize::from(span.channels);
    let stride = span.target.bytes_per_sample().saturating_mul(channels);
    if stride == 0 {
        return;
    }
    if span.preserve {
        write_pcm_bytes(
            destination,
            frames,
            0,
            destination.len() / stride,
            channels,
            span.target,
            GainPolicy::Preserve.with_target(volume),
        );
    } else {
        processor.pack(
            destination,
            frames,
            channels,
            span.target,
            if span.has_hw_volume {
                1.0
            } else {
                load_volume(volume)
            },
        );
    }
}
