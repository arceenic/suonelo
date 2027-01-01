use super::{OUTPUT, addr_elem, get_prop, has_prop, is_prop_settable, set_prop};
use crate::player::output::VolumeControl;
use objc2_core_audio as ca;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub(super) const VIRTUAL_MAIN_VOLUME_SELECTOR: u32 = 0x766d_7663; // 'vmvc'

pub(super) const VOLUME_LISTENER_ADDRS: [ca::AudioObjectPropertyAddress; 4] = [
    ca::AudioObjectPropertyAddress {
        mSelector: ca::kAudioDevicePropertyVolumeScalar,
        mScope: ca::kAudioObjectPropertyScopeOutput,
        mElement: ca::kAudioObjectPropertyElementMain,
    },
    ca::AudioObjectPropertyAddress {
        mSelector: ca::kAudioDevicePropertyVolumeScalar,
        mScope: ca::kAudioObjectPropertyScopeOutput,
        mElement: 1,
    },
    ca::AudioObjectPropertyAddress {
        mSelector: VIRTUAL_MAIN_VOLUME_SELECTOR,
        mScope: ca::kAudioObjectPropertyScopeOutput,
        mElement: ca::kAudioObjectPropertyElementMain,
    },
    ca::AudioObjectPropertyAddress {
        mSelector: ca::kAudioDevicePropertyMute,
        mScope: ca::kAudioObjectPropertyScopeOutput,
        mElement: ca::kAudioObjectPropertyElementMain,
    },
];

pub(super) struct HardwareVolumeBinding {
    pub control: Option<VolumeControl>,
    pub initial_volume: Option<f32>,
    pub hardware_volume_control: bool,
    pub poller: Option<Arc<dyn Fn() -> Option<f32> + Send + Sync>>,
}

fn read_f32_output(dev: ca::AudioObjectID, selector: u32, element: u32) -> Option<f32> {
    let a = addr_elem(selector, OUTPUT, element);
    if !has_prop(dev, a) {
        return None;
    }
    get_prop::<f32>(dev, a).ok().filter(|v| v.is_finite())
}

fn read_u32_output(dev: ca::AudioObjectID, selector: u32, element: u32) -> Option<u32> {
    let a = addr_elem(selector, OUTPUT, element);
    if !has_prop(dev, a) {
        return None;
    }
    get_prop::<u32>(dev, a).ok()
}

pub(super) fn get_readable_output_volume(dev: ca::AudioObjectID, channels: u32) -> Option<f32> {
    if let Some(v) = read_f32_output(dev, ca::kAudioDevicePropertyVolumeScalar, 0) {
        return Some(v.clamp(0.0, 1.0));
    }
    if let Some(v) = read_f32_output(dev, VIRTUAL_MAIN_VOLUME_SELECTOR, 0) {
        return Some(v.clamp(0.0, 1.0));
    }
    let mut sum = 0.0_f32;
    let mut count = 0_u32;
    for ch in 1..=channels.min(2) {
        if let Some(v) = read_f32_output(dev, ca::kAudioDevicePropertyVolumeScalar, ch) {
            sum += v;
            count += 1;
        }
    }
    (count > 0).then(|| (sum / count as f32).clamp(0.0, 1.0))
}

pub(super) fn is_hardware_volume_settable(dev: ca::AudioObjectID, channels: u32) -> bool {
    if is_prop_settable(
        dev,
        addr_elem(ca::kAudioDevicePropertyVolumeScalar, OUTPUT, 0),
    ) || is_prop_settable(dev, addr_elem(VIRTUAL_MAIN_VOLUME_SELECTOR, OUTPUT, 0))
    {
        return true;
    }
    (1..=channels.min(2)).any(|ch| {
        is_prop_settable(
            dev,
            addr_elem(ca::kAudioDevicePropertyVolumeScalar, OUTPUT, ch),
        )
    })
}

pub(super) fn set_hardware_volume(
    dev: ca::AudioObjectID,
    channels: u32,
    scalar: f32,
) -> Result<f32, String> {
    let clamped = scalar.clamp(0.0, 1.0);
    let write_f32 = |selector: u32, element: u32| -> bool {
        let a = addr_elem(selector, OUTPUT, element);
        is_prop_settable(dev, a) && set_prop(dev, a, &clamped) == 0
    };
    if write_f32(ca::kAudioDevicePropertyVolumeScalar, 0)
        || write_f32(VIRTUAL_MAIN_VOLUME_SELECTOR, 0)
    {
        return Ok(get_readable_output_volume(dev, channels).unwrap_or(clamped));
    }
    let mut any_ok = false;
    for ch in 1..=channels.min(2) {
        if write_f32(ca::kAudioDevicePropertyVolumeScalar, ch) {
            any_ok = true;
        }
    }
    if any_ok {
        Ok(get_readable_output_volume(dev, channels).unwrap_or(clamped))
    } else {
        Err("Device does not expose writable hardware volume.".into())
    }
}

pub(super) fn get_hardware_mute(dev: ca::AudioObjectID, channels: u32) -> Option<bool> {
    if let Some(m) = read_u32_output(dev, ca::kAudioDevicePropertyMute, 0) {
        return Some(m != 0);
    }
    let mut found = false;
    let mut all_muted = true;
    for ch in 1..=channels.min(2) {
        if let Some(m) = read_u32_output(dev, ca::kAudioDevicePropertyMute, ch) {
            found = true;
            if m == 0 {
                all_muted = false;
            }
        }
    }
    found.then_some(all_muted)
}

pub(super) fn is_hardware_mute_settable(dev: ca::AudioObjectID, channels: u32) -> bool {
    if is_prop_settable(dev, addr_elem(ca::kAudioDevicePropertyMute, OUTPUT, 0)) {
        return true;
    }
    (1..=channels.min(2))
        .any(|ch| is_prop_settable(dev, addr_elem(ca::kAudioDevicePropertyMute, OUTPUT, ch)))
}

pub(super) fn set_hardware_mute(
    dev: ca::AudioObjectID,
    channels: u32,
    muted: bool,
) -> Result<bool, String> {
    let val = u32::from(muted);
    let write_mute = |element: u32| -> bool {
        let a = addr_elem(ca::kAudioDevicePropertyMute, OUTPUT, element);
        is_prop_settable(dev, a) && set_prop(dev, a, &val) == 0
    };
    if write_mute(0) {
        return Ok(get_hardware_mute(dev, channels).unwrap_or(muted));
    }
    let mut any_ok = false;
    for ch in 1..=channels.min(2) {
        if write_mute(ch) {
            any_ok = true;
        }
    }
    if any_ok {
        Ok(get_hardware_mute(dev, channels).unwrap_or(muted))
    } else {
        Err("Device does not expose writable hardware mute.".into())
    }
}

/// Read effective DAC volume without mutating hardware (`0.0` when hardware-muted).
pub(super) fn effective_hardware_volume(dev: ca::AudioObjectID, channels: u32) -> Option<f32> {
    if get_hardware_mute(dev, channels) == Some(true) {
        return Some(0.0);
    }
    get_readable_output_volume(dev, channels)
}

/// Build an Exclusive-mode Core Audio HAL hardware DAC volume controller and external-change poller.
///
/// Never mutates or raises DAC volume during initialization; reads current level as `initial_volume`.
pub(super) fn build_hardware_volume_binding(
    dev: ca::AudioObjectID,
    channels: u32,
    volume_dirty: Arc<AtomicBool>,
    session_open: Arc<AtomicBool>,
) -> HardwareVolumeBinding {
    let volume_writable = is_hardware_volume_settable(dev, channels);
    let mute_writable = is_hardware_mute_settable(dev, channels);
    if !volume_writable {
        return HardwareVolumeBinding {
            control: None,
            initial_volume: None,
            hardware_volume_control: false,
            poller: None,
        };
    }

    let initial = effective_hardware_volume(dev, channels);
    let last_written = Arc::new(AtomicU32::new(initial.unwrap_or(-1.0).to_bits()));

    let write_open = session_open.clone();
    let write_last = last_written.clone();
    let control: VolumeControl = Arc::new(move |level: f32| {
        if !write_open.load(Ordering::Acquire) || !level.is_finite() {
            return;
        }
        let clamped = level.clamp(0.0, 1.0);
        write_last.store(clamped.to_bits(), Ordering::Release);
        let _ = set_hardware_volume(dev, channels, clamped);
        if mute_writable {
            let _ = set_hardware_mute(dev, channels, clamped <= 0.0);
        }
    });

    let poll_open = session_open;
    let poll_last = last_written;
    let poller: Arc<dyn Fn() -> Option<f32> + Send + Sync> = Arc::new(move || {
        if !poll_open.load(Ordering::Acquire) || !volume_dirty.swap(false, Ordering::AcqRel) {
            return None;
        }
        let actual = effective_hardware_volume(dev, channels)?;
        let last = f32::from_bits(poll_last.load(Ordering::Acquire));
        if last >= 0.0 && (actual - last).abs() < 0.005 {
            return None;
        }
        poll_last.store(actual.to_bits(), Ordering::Release);
        Some(actual)
    });

    HardwareVolumeBinding {
        control: Some(control),
        initial_volume: initial,
        hardware_volume_control: true,
        poller: Some(poller),
    }
}
