use super::{
    GLOBAL, OUTPUT, SYS, addr, cf_str, get_prop, get_prop_vec, has_prop, is_prop_settable, set_prop,
};
use crate::player::dto::{AudioTransportKind, BluetoothCodec};
use crate::player::output::classify::{
    AIRPLAY_UNAVAILABLE_REASON, DeviceCapability, EXCLUSIVE_UNSUPPORTED_REASON,
    VIRTUAL_UNAVAILABLE_REASON,
};
use libc::pid_t;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use std::ffi::c_void;
use std::mem::{MaybeUninit, offset_of, size_of};
use std::ptr::{NonNull, null};

// FourCC constants from CoreAudio/AudioHardwareBase.h.
pub(super) const TRANSPORT_BUILT_IN: u32 = 0x626c_746e; // 'bltn'
pub(super) const TRANSPORT_AGGREGATE: u32 = 0x6772_7570; // 'grup'
pub(super) const TRANSPORT_VIRTUAL: u32 = 0x7669_7274; // 'virt'
pub(super) const TRANSPORT_PCI: u32 = 0x7063_6920; // 'pci '
pub(super) const TRANSPORT_USB: u32 = 0x7573_6220; // 'usb '
pub(super) const TRANSPORT_FIREWIRE: u32 = 0x3133_3934; // '1394'
pub(super) const TRANSPORT_BLUETOOTH: u32 = 0x626c_7565; // 'blue'
pub(super) const TRANSPORT_BLUETOOTH_LE: u32 = 0x626c_6561; // 'blea'
pub(super) const TRANSPORT_HDMI: u32 = 0x6864_6d69; // 'hdmi'
pub(super) const TRANSPORT_DISPLAYPORT: u32 = 0x6470_7274; // 'dprt'
pub(super) const TRANSPORT_AIRPLAY: u32 = 0x6169_7270; // 'airp'
pub(super) const TRANSPORT_AVB: u32 = 0x6561_7662; // 'eavb'
pub(super) const TRANSPORT_THUNDERBOLT: u32 = 0x7468_756e; // 'thun'
pub(super) const TRANSPORT_CONTINUITY_WIRED: u32 = 0x6363_7764; // 'ccwd'
pub(super) const TRANSPORT_CONTINUITY_WIRELESS: u32 = 0x6363_776c; // 'ccwl'
pub(super) const TRANSPORT_CONTINUITY_LEGACY: u32 = 0x6363_6170; // 'ccap'

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TransportType {
    BuiltIn,
    Usb,
    Thunderbolt,
    FireWire,
    Pci,
    Hdmi,
    DisplayPort,
    Avb,
    Bluetooth,
    BluetoothLe,
    AirPlay,
    Aggregate,
    Virtual,
    ContinuityCapture,
    Unknown(u32),
}

impl TransportType {
    pub(super) fn from_fourcc(code: u32) -> Self {
        match code {
            TRANSPORT_BUILT_IN => Self::BuiltIn,
            TRANSPORT_USB => Self::Usb,
            TRANSPORT_THUNDERBOLT => Self::Thunderbolt,
            TRANSPORT_FIREWIRE => Self::FireWire,
            TRANSPORT_PCI => Self::Pci,
            TRANSPORT_HDMI => Self::Hdmi,
            TRANSPORT_DISPLAYPORT => Self::DisplayPort,
            TRANSPORT_AVB => Self::Avb,
            TRANSPORT_BLUETOOTH => Self::Bluetooth,
            TRANSPORT_BLUETOOTH_LE => Self::BluetoothLe,
            TRANSPORT_AIRPLAY => Self::AirPlay,
            TRANSPORT_AGGREGATE => Self::Aggregate,
            TRANSPORT_VIRTUAL => Self::Virtual,
            TRANSPORT_CONTINUITY_WIRED
            | TRANSPORT_CONTINUITY_WIRELESS
            | TRANSPORT_CONTINUITY_LEGACY => Self::ContinuityCapture,
            other => Self::Unknown(other),
        }
    }

    /// Returns `Some(reason)` when this transport must be refused for bit-perfect exclusive mode.
    pub(super) fn rejection_reason(self) -> Option<&'static str> {
        match self {
            Self::Bluetooth | Self::BluetoothLe => {
                Some("Bluetooth audio devices are refused (lossy wireless transport).")
            }
            Self::AirPlay => Some("AirPlay devices are refused (networked/resampled transport)."),
            Self::Aggregate => {
                Some("Aggregate devices are refused (software-combined clock/streams).")
            }
            Self::Virtual => Some("Virtual audio devices are refused (no physical DAC)."),
            Self::ContinuityCapture => Some("Continuity devices are refused."),
            _ => None,
        }
    }

    pub(super) fn display_name(self) -> String {
        match self {
            Self::BuiltIn => "built-in".into(),
            Self::Usb => "usb".into(),
            Self::Thunderbolt => "thunderbolt".into(),
            Self::FireWire => "firewire".into(),
            Self::Pci => "pci".into(),
            Self::Hdmi => "hdmi".into(),
            Self::DisplayPort => "displayport".into(),
            Self::Avb => "avb".into(),
            Self::Bluetooth => "bluetooth".into(),
            Self::BluetoothLe => "bluetooth-le".into(),
            Self::AirPlay => "airplay".into(),
            Self::Aggregate => "aggregate".into(),
            Self::Virtual => "virtual".into(),
            Self::ContinuityCapture => "continuity".into(),
            Self::Unknown(0) => "unknown".into(),
            Self::Unknown(code) => format!("unknown ({})", format_fourcc(code)),
        }
    }
}

pub(super) fn format_fourcc(code: u32) -> String {
    let bytes = code.to_be_bytes();
    if bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
        format!("'{}'", String::from_utf8_lossy(&bytes))
    } else {
        format!("0x{code:08x}")
    }
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedDevice {
    pub id: ca::AudioObjectID,
    pub uid: String,
    pub name: String,
    pub transport: TransportType,
    pub output_channels: u32,
}

pub(super) fn buffer_list_channel_sum(raw: &[u8], header_size: usize) -> u32 {
    if raw.len() < header_size.max(4) {
        return 0;
    }
    let num_buffers = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let buf_size = size_of::<cat::AudioBuffer>();
    let max_buffers = (raw.len() - header_size) / buf_size;
    let mut sum = 0_u32;
    for i in 0..(num_buffers as usize).min(max_buffers) {
        // SAFETY: `header_size + (i + 1) * buf_size <= raw.len()` is guaranteed by `max_buffers`.
        let buf = unsafe {
            raw.as_ptr()
                .add(header_size + i * buf_size)
                .cast::<cat::AudioBuffer>()
                .read_unaligned()
        };
        sum = sum.saturating_add(buf.mNumberChannels);
    }
    sum
}

pub(super) fn output_channel_count(dev: ca::AudioObjectID) -> u32 {
    let a = addr(ca::kAudioDevicePropertyStreamConfiguration, OUTPUT);
    let mut size = 0_u32;
    // SAFETY: `a` and `size` are valid stack pointers for querying property byte size.
    let status = unsafe {
        ca::AudioObjectGetPropertyDataSize(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    let header_size = offset_of!(cat::AudioBufferList, mBuffers);
    if status != 0 || (size as usize) < header_size {
        return 0;
    }
    let elem_size = size_of::<cat::AudioBufferList>();
    let elems = (size as usize).div_ceil(elem_size).max(1);
    let mut storage = vec![MaybeUninit::<cat::AudioBufferList>::zeroed(); elems];
    let cap_bytes = elems * elem_size;
    let mut actual_bytes = (size as usize).min(cap_bytes) as u32;
    let Some(ptr) = NonNull::new(storage.as_mut_ptr().cast::<c_void>()) else {
        return 0;
    };
    // SAFETY: `storage` is zero-initialized and aligned for `AudioBufferList`, and
    // `actual_bytes <= cap_bytes`.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut actual_bytes),
            ptr,
        )
    };
    if status != 0 {
        return 0;
    }
    let len = (actual_bytes as usize).min(cap_bytes);
    // SAFETY: Every byte of `storage` was zero-initialized before the Core Audio call, so all
    // `len <= cap_bytes` bytes (including struct padding) are initialized `u8` values.
    let raw = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), len) };
    buffer_list_channel_sum(raw, header_size)
}

pub(super) fn transport_type(dev: ca::AudioObjectID) -> TransportType {
    let code =
        get_prop::<u32>(dev, addr(ca::kAudioDevicePropertyTransportType, GLOBAL)).unwrap_or(0);
    TransportType::from_fourcc(code)
}

pub(super) fn device_uid(dev: ca::AudioObjectID) -> String {
    cf_str(dev, ca::kAudioDevicePropertyDeviceUID).unwrap_or_else(|| dev.to_string())
}

pub(super) fn device_name(dev: ca::AudioObjectID) -> String {
    cf_str(dev, ca::kAudioObjectPropertyName).unwrap_or_else(|| device_uid(dev))
}

pub(super) fn hog_scope(dev: ca::AudioObjectID) -> Option<ca::AudioObjectPropertyScope> {
    [GLOBAL, OUTPUT]
        .into_iter()
        .find(|&scope| is_prop_settable(dev, addr(ca::kAudioDevicePropertyHogMode, scope)))
}

pub(super) fn hog_pid(dev: ca::AudioObjectID) -> Result<pid_t, String> {
    for scope in [GLOBAL, OUTPUT] {
        let a = addr(ca::kAudioDevicePropertyHogMode, scope);
        if has_prop(dev, a)
            && let Ok(pid) = get_prop::<pid_t>(dev, a)
        {
            return Ok(pid);
        }
    }
    Err(format!("Device {dev} does not support hog mode."))
}

pub(super) fn set_hog_pid(
    dev: ca::AudioObjectID,
    scope: ca::AudioObjectPropertyScope,
    pid: pid_t,
) -> Result<(), String> {
    let status = set_prop(dev, addr(ca::kAudioDevicePropertyHogMode, scope), &pid);
    if status != 0 {
        return Err(format!(
            "Failed setting hog mode on device {dev} (OSStatus {status})."
        ));
    }
    Ok(())
}

pub(super) fn classify_transport(
    transport: TransportType,
    has_output: bool,
    hoggable: bool,
) -> DeviceCapability {
    match transport {
        TransportType::Bluetooth | TransportType::BluetoothLe => {
            // CoreAudio does not expose the active A2DP codec; fail safe to Shared Mode.
            DeviceCapability::bluetooth_shared(BluetoothCodec::Unknown)
        }
        TransportType::AirPlay => {
            DeviceCapability::shared(AudioTransportKind::AirPlay, AIRPLAY_UNAVAILABLE_REASON)
        }
        TransportType::Aggregate | TransportType::Virtual | TransportType::ContinuityCapture => {
            DeviceCapability::shared(AudioTransportKind::Virtual, VIRTUAL_UNAVAILABLE_REASON)
        }
        TransportType::BuiltIn
        | TransportType::Usb
        | TransportType::Thunderbolt
        | TransportType::FireWire
        | TransportType::Pci
        | TransportType::Hdmi
        | TransportType::DisplayPort
        | TransportType::Avb => {
            if has_output && hoggable {
                DeviceCapability::exclusive(AudioTransportKind::Wired)
            } else {
                DeviceCapability::shared(AudioTransportKind::Wired, EXCLUSIVE_UNSUPPORTED_REASON)
            }
        }
        TransportType::Unknown(_) => {
            if has_output && hoggable {
                DeviceCapability::exclusive(AudioTransportKind::Unknown)
            } else {
                DeviceCapability::shared(AudioTransportKind::Unknown, EXCLUSIVE_UNSUPPORTED_REASON)
            }
        }
    }
}

pub(super) fn device_capability(dev: ca::AudioObjectID) -> DeviceCapability {
    classify_transport(
        transport_type(dev),
        output_channel_count(dev) > 0,
        hog_scope(dev).is_some(),
    )
}

pub(super) fn is_device_alive(dev: ca::AudioObjectID) -> bool {
    let a = addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL);
    let mut size = size_of::<u32>() as u32;
    let mut alive = 0_u32;
    // SAFETY: `a`, `size`, and `alive` point to valid stack storage for the synchronous query.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            dev,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut alive).cast(),
        )
    };
    if status == 0 && size as usize == size_of::<u32>() {
        alive != 0
    } else {
        status == ca::kAudioHardwareUnknownPropertyError
    }
}

/// Resolves the effective macOS system default output ID when Core Audio reports `0`
/// (which macOS does whenever a process—including suonelo—holds hog mode on the default output).
pub(super) fn pick_effective_default(
    reported_default: Option<ca::AudioObjectID>,
    live_outputs: &[(ca::AudioObjectID, Option<pid_t>)],
    my_pid: pid_t,
) -> Option<ca::AudioObjectID> {
    if let Some(id) = reported_default
        && live_outputs.iter().any(|&(dev, _)| dev == id)
    {
        return Some(id);
    }
    if let Some(&(dev, _)) = live_outputs
        .iter()
        .find(|&&(_, owner)| owner == Some(my_pid))
    {
        return Some(dev);
    }
    let mut external_hogged = live_outputs
        .iter()
        .filter_map(|&(dev, owner)| owner.filter(|&pid| pid > 0).map(|_| dev));
    let first = external_hogged.next()?;
    external_hogged.next().is_none().then_some(first)
}

pub(super) fn effective_default_output_device(
    live_output_ids: &[ca::AudioObjectID],
) -> Option<ca::AudioObjectID> {
    let reported = default_output_device();
    if let Some(id) = reported
        && live_output_ids.contains(&id)
    {
        return Some(id);
    }
    let owners: Vec<(ca::AudioObjectID, Option<pid_t>)> = live_output_ids
        .iter()
        .map(|&dev| (dev, hog_pid(dev).ok()))
        .collect();
    pick_effective_default(reported, &owners, std::process::id() as pid_t)
}

pub(super) fn default_output_device() -> Option<ca::AudioObjectID> {
    get_prop::<ca::AudioObjectID>(
        SYS,
        addr(ca::kAudioHardwarePropertyDefaultOutputDevice, GLOBAL),
    )
    .ok()
    .filter(|&id| id != 0)
}

pub(super) fn all_devices() -> Result<Vec<ca::AudioObjectID>, String> {
    get_prop_vec(SYS, addr(ca::kAudioHardwarePropertyDevices, GLOBAL))
}

pub(super) fn resolve_device(
    requested_id: Option<&str>,
    exclusive: bool,
) -> Result<ResolvedDevice, String> {
    let dev = match requested_id {
        Some(target) => find_requested_device(target)?,
        None => resolve_default_device()?,
    };
    let info = ResolvedDevice {
        id: dev,
        uid: device_uid(dev),
        name: device_name(dev),
        transport: transport_type(dev),
        output_channels: output_channel_count(dev),
    };
    if info.output_channels == 0 {
        return Err(format!(
            "Device '{}' has no audio output channels.",
            info.name
        ));
    }
    if exclusive && let Some(reason) = info.transport.rejection_reason() {
        return Err(format!(
            "Exclusive mode rejected '{}' [{}]: {reason}",
            info.name,
            info.transport.display_name()
        ));
    }
    Ok(info)
}

fn find_requested_device(target: &str) -> Result<ca::AudioObjectID, String> {
    let devices = all_devices()?;
    devices
        .into_iter()
        .find(|&d| {
            is_device_alive(d)
                && output_channel_count(d) > 0
                && (cf_str(d, ca::kAudioDevicePropertyDeviceUID).as_deref() == Some(target)
                    || d.to_string() == target)
        })
        .ok_or_else(|| format!("Selected audio device '{target}' not found."))
}

fn resolve_default_device() -> Result<ca::AudioObjectID, String> {
    if let Some(id) = default_output_device() {
        return Ok(id);
    }
    // macOS quirk: when a process (including suonelo) holds hog mode on the default output,
    // `kAudioHardwarePropertyDefaultOutputDevice` returns 0.
    let my_pid = std::process::id() as pid_t;
    let mut external_hog: Option<(String, pid_t)> = None;
    if let Ok(all) = all_devices() {
        for dev in all {
            if is_device_alive(dev)
                && output_channel_count(dev) > 0
                && let Ok(owner) = hog_pid(dev)
            {
                if owner == my_pid {
                    return Ok(dev);
                }
                if owner > 0 && external_hog.is_none() {
                    external_hog = Some((device_name(dev), owner));
                }
            }
        }
    }
    if let Some((name, owner)) = external_hog {
        return Err(format!(
            "Default output unavailable: '{name}' is already in exclusive (hog) mode owned by pid {owner}."
        ));
    }
    Err("No default macOS audio output device found.".into())
}
