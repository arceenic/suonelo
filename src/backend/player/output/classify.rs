//! Pure, metadata-only audio transport and Bluetooth codec classification helpers.

use crate::player::dto::{AudioTransportKind, BluetoothCodec};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const AIRPLAY_UNAVAILABLE_REASON: &str =
    "AirPlay devices don\u{2019}t support bit-perfect playback. Using shared mode.";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const VIRTUAL_UNAVAILABLE_REASON: &str = "Virtual or aggregate audio devices don\u{2019}t support bit-perfect playback. Using shared mode.";
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) const SYSTEM_MIXER_UNAVAILABLE_REASON: &str = "System mixer outputs don\u{2019}t support bit-perfect playback. Choose a direct hardware output for exclusive mode.";
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) const SYSTEM_MIXER_BT_LOSSLESS_REASON: &str = "System mixer outputs don\u{2019}t support bit-perfect playback even with lossless Bluetooth. Playing in shared mode.";
pub(crate) const EXCLUSIVE_UNSUPPORTED_REASON: &str =
    "This audio device doesn\u{2019}t support exclusive mode. Using shared mode.";
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const BLUETOOTH_CEILING_FALLBACK_REASON: &str = "This Bluetooth device couldn\u{2019}t play this track\u{2019}s format bit-perfectly. Playing in shared mode.";

const WINDOWS_BT_ENUMERATORS: &[&str] =
    &["BTHENUM", "BTHHFENUM", "BTHLE", "BTHLEDEVICE", "BTHMODEM"];

const WINDOWS_BT_ID_TOKENS: &[&str] = &[
    "BTHENUM\\",
    "BTHHFENUM\\",
    "BTHLE\\",
    "BTHLEDEVICE\\",
    "BTHMODEM\\",
    "BTHENUM#",
    "BTHHFENUM#",
    "BTHLE#",
    "BTHLEDEVICE#",
    "BTHMODEM#",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeviceCapability {
    pub supports_exclusive: bool,
    pub transport_kind: AudioTransportKind,
    pub bluetooth_codec: Option<BluetoothCodec>,
    pub exclusive_unavailable_reason: Option<String>,
}

impl DeviceCapability {
    pub(crate) fn exclusive(transport_kind: AudioTransportKind) -> Self {
        Self {
            supports_exclusive: true,
            transport_kind,
            bluetooth_codec: None,
            exclusive_unavailable_reason: None,
        }
    }

    pub(crate) fn shared(transport_kind: AudioTransportKind, reason: impl Into<String>) -> Self {
        Self {
            supports_exclusive: false,
            transport_kind,
            bluetooth_codec: None,
            exclusive_unavailable_reason: Some(reason.into()),
        }
    }

    /// Build a shared-only Bluetooth capability enforcing the fail-safe rule.
    pub(crate) fn bluetooth_shared(codec: BluetoothCodec) -> Self {
        let reason = if codec.supports_bit_perfect() {
            EXCLUSIVE_UNSUPPORTED_REASON.into()
        } else {
            bluetooth_unavailable_reason(codec)
        };
        Self {
            supports_exclusive: false,
            transport_kind: AudioTransportKind::Bluetooth,
            bluetooth_codec: Some(codec),
            exclusive_unavailable_reason: Some(reason),
        }
    }

    /// Build a Bluetooth capability that unlocks exclusive mode only for verified lossless codecs.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn bluetooth_exclusive_capable(codec: BluetoothCodec) -> Self {
        if codec.supports_bit_perfect() {
            Self {
                supports_exclusive: true,
                transport_kind: AudioTransportKind::Bluetooth,
                bluetooth_codec: Some(codec),
                exclusive_unavailable_reason: None,
            }
        } else {
            Self::bluetooth_shared(codec)
        }
    }
}

pub(crate) fn bluetooth_unavailable_reason(codec: BluetoothCodec) -> String {
    match codec.label() {
        Some(label) if !codec.supports_bit_perfect() => {
            format!(
                "Bluetooth ({label}) doesn\u{2019}t support bit-perfect playback. Using shared mode."
            )
        }
        _ => {
            "Bluetooth devices don\u{2019}t support bit-perfect playback. Using shared mode.".into()
        }
    }
}

/// Classify a Windows audio device strictly from PnP enumerator and hardware/instance IDs.
/// Friendly display names are intentionally never accepted or inspected.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn classify_windows_pnp(enumerator: Option<&str>, ids: &[&str]) -> AudioTransportKind {
    let has_bt_enum = enumerator.is_some_and(|raw| {
        let trimmed = raw.trim();
        WINDOWS_BT_ENUMERATORS
            .iter()
            .any(|bt| trimmed.eq_ignore_ascii_case(bt))
    });
    if has_bt_enum {
        return AudioTransportKind::Bluetooth;
    }

    let has_bt_id = ids.iter().any(|raw| {
        let upper = raw.to_ascii_uppercase();
        WINDOWS_BT_ID_TOKENS.iter().any(|tok| upper.contains(tok))
    });
    if has_bt_id {
        return AudioTransportKind::Bluetooth;
    }

    let has_metadata = enumerator.is_some_and(|e| !e.trim().is_empty())
        || ids.iter().any(|id| !id.trim().is_empty());
    if has_metadata {
        AudioTransportKind::Wired
    } else {
        AudioTransportKind::Unknown
    }
}

/// Decode BlueZ `org.bluez.MediaTransport1` A2DP `Codec` and vendor `Configuration` bytes.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn parse_bluez_a2dp_codec(codec: u8, config: &[u8]) -> BluetoothCodec {
    match codec {
        0x00 => BluetoothCodec::Sbc,
        0x02 => BluetoothCodec::Aac,
        0x06 => BluetoothCodec::Lc3,
        0xFF => parse_vendor_codec(config),
        _ => BluetoothCodec::Unknown,
    }
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_vendor_codec(config: &[u8]) -> BluetoothCodec {
    if config.len() < 6 {
        return BluetoothCodec::Unknown;
    }
    let vendor_id = u32::from_le_bytes([config[0], config[1], config[2], config[3]]);
    let codec_id = u16::from_le_bytes([config[4], config[5]]);
    match (vendor_id, codec_id) {
        (0x0000_004F, 0x0001) => BluetoothCodec::Aptx,
        (0x0000_00D7, 0x0024) => BluetoothCodec::AptxHd,
        (0x0000_00D7, 0x00AD) => {
            if config.len() >= 11 && (config[10] & 0x01) != 0 {
                BluetoothCodec::AptxLossless
            } else {
                BluetoothCodec::Unknown
            }
        }
        (0x0000_012D, 0x00AA) => BluetoothCodec::Ldac,
        _ => BluetoothCodec::Unknown,
    }
}

/// Extract the ALSA card index or name token from `hw:`, `plughw:`, `iec958:`, or `hdmi:` IDs.
/// Supports both positional (`hw:Headphones,0`) and `CARD=` (`iec958:CARD=DAC,DEV=0`) syntax.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn extract_alsa_card_token(device_id: &str) -> Option<&str> {
    let rest = ["hw:", "plughw:", "iec958:", "hdmi:"]
        .into_iter()
        .find_map(|prefix| device_id.strip_prefix(prefix))?;
    for part in rest.split(',') {
        let trimmed = part.trim();
        if let Some(val) = trimmed
            .strip_prefix("CARD=")
            .or_else(|| trimmed.strip_prefix("card="))
        {
            let token = val.trim();
            return (!token.is_empty()).then_some(token);
        }
    }
    let first = rest.split(',').next().unwrap_or(rest).trim();
    (!first.is_empty() && !first.contains('=')).then_some(first)
}

/// Classify a Linux ALSA card strictly from its resolved sysfs device/subsystem path.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn classify_linux_sysfs_path(path: &str) -> AudioTransportKind {
    let lower = path.trim().to_ascii_lowercase();
    if lower == "bluetooth" || lower.contains("/bluetooth/") || lower.ends_with("/bluetooth") {
        AudioTransportKind::Bluetooth
    } else {
        AudioTransportKind::Wired
    }
}

/// Shared mixers (`default`, `pipewire`, `pulse`) always stay shared for truthful signal paths.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn classify_linux_shared_mixer(
    active_bt_codec: Option<BluetoothCodec>,
) -> DeviceCapability {
    match active_bt_codec {
        Some(codec) => {
            let reason = if codec.supports_bit_perfect() {
                SYSTEM_MIXER_BT_LOSSLESS_REASON.into()
            } else {
                bluetooth_unavailable_reason(codec)
            };
            DeviceCapability {
                supports_exclusive: false,
                transport_kind: AudioTransportKind::Bluetooth,
                bluetooth_codec: Some(codec),
                exclusive_unavailable_reason: Some(reason),
            }
        }
        None => DeviceCapability::shared(
            AudioTransportKind::SystemMixer,
            SYSTEM_MIXER_UNAVAILABLE_REASON,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_capability_fails_safe_for_unknown_and_lossy_codecs() {
        for codec in [
            BluetoothCodec::Unknown,
            BluetoothCodec::Sbc,
            BluetoothCodec::Aac,
            BluetoothCodec::Aptx,
            BluetoothCodec::AptxHd,
            BluetoothCodec::Ldac,
            BluetoothCodec::Lc3,
        ] {
            assert!(!codec.supports_bit_perfect());
            let cap = DeviceCapability::bluetooth_exclusive_capable(codec);
            assert!(!cap.supports_exclusive);
            assert_eq!(cap.transport_kind, AudioTransportKind::Bluetooth);
            assert_eq!(cap.bluetooth_codec, Some(codec));
            assert!(cap.exclusive_unavailable_reason.is_some());
        }
        let lossless = DeviceCapability::bluetooth_exclusive_capable(BluetoothCodec::AptxLossless);
        assert!(lossless.supports_exclusive);
        assert!(lossless.exclusive_unavailable_reason.is_none());

        let lossless_blocked = DeviceCapability::bluetooth_shared(BluetoothCodec::AptxLossless);
        assert!(!lossless_blocked.supports_exclusive);
        assert_eq!(
            lossless_blocked.exclusive_unavailable_reason.as_deref(),
            Some(EXCLUSIVE_UNSUPPORTED_REASON)
        );
    }

    #[test]
    fn windows_pnp_classification_uses_metadata_only_and_preserves_bt_named_usb_dacs() {
        for bt_enum in ["BTHENUM", "bthhfenum", "BTHLE", "BthLeDevice", "BTHMODEM"] {
            assert_eq!(
                classify_windows_pnp(Some(bt_enum), &[]),
                AudioTransportKind::Bluetooth
            );
        }
        assert_eq!(
            classify_windows_pnp(Some("SWD"), &[r"\\?\BTHENUM#DEV_00112233#7&abc"]),
            AudioTransportKind::Bluetooth
        );
        assert_eq!(
            classify_windows_pnp(Some("SWD"), &[r"BTHHFENUM\BthHFPAudio\8&123"]),
            AudioTransportKind::Bluetooth
        );
        // Wired USB DACs whose product names might contain "BT" or "Bluetooth" remain Wired.
        assert_eq!(
            classify_windows_pnp(Some("USB"), &[r"USB\VID_2972&PID_0055\FiiO_K7_BT"],),
            AudioTransportKind::Wired
        );
        assert_eq!(
            classify_windows_pnp(
                Some("HDAUDIO"),
                &[r"HDAUDIO\FUNC_01&VEN_10EC&DEV_0897\Topping_DX3_Bluetooth"],
            ),
            AudioTransportKind::Wired
        );
        assert_eq!(classify_windows_pnp(None, &[]), AudioTransportKind::Unknown);
    }

    #[test]
    fn bluez_a2dp_codec_parser_handles_all_codecs_and_malformed_inputs() {
        assert_eq!(parse_bluez_a2dp_codec(0x00, &[]), BluetoothCodec::Sbc);
        assert_eq!(parse_bluez_a2dp_codec(0x02, &[]), BluetoothCodec::Aac);
        assert_eq!(parse_bluez_a2dp_codec(0x06, &[]), BluetoothCodec::Lc3);
        assert_eq!(parse_bluez_a2dp_codec(0x42, &[]), BluetoothCodec::Unknown);

        // Vendor-specific truncated / malformed slices never panic.
        assert_eq!(parse_bluez_a2dp_codec(0xFF, &[]), BluetoothCodec::Unknown);
        assert_eq!(
            parse_bluez_a2dp_codec(0xFF, &[0x4F, 0x00, 0x00]),
            BluetoothCodec::Unknown
        );

        let aptx = [0x4F, 0x00, 0x00, 0x00, 0x01, 0x00];
        let aptx_hd = [0xD7, 0x00, 0x00, 0x00, 0x24, 0x00];
        let ldac = [0x2D, 0x01, 0x00, 0x00, 0xAA, 0x00];
        let mut aptx_adaptive_lossy = [0xD7, 0x00, 0x00, 0x00, 0xAD, 0x00, 0, 0, 0, 0, 0x00];
        assert_eq!(parse_bluez_a2dp_codec(0xFF, &aptx), BluetoothCodec::Aptx);
        assert_eq!(
            parse_bluez_a2dp_codec(0xFF, &aptx_hd),
            BluetoothCodec::AptxHd
        );
        assert_eq!(parse_bluez_a2dp_codec(0xFF, &ldac), BluetoothCodec::Ldac);
        assert_eq!(
            parse_bluez_a2dp_codec(0xFF, &aptx_adaptive_lossy),
            BluetoothCodec::Unknown
        );
        assert_eq!(
            parse_bluez_a2dp_codec(0xFF, &aptx_adaptive_lossy[..6]),
            BluetoothCodec::Unknown
        );
        aptx_adaptive_lossy[10] = 0x01;
        assert_eq!(
            parse_bluez_a2dp_codec(0xFF, &aptx_adaptive_lossy),
            BluetoothCodec::AptxLossless
        );
    }

    #[test]
    fn linux_sysfs_and_shared_mixer_classification() {
        assert_eq!(
            classify_linux_sysfs_path("/sys/devices/virtual/bluetooth/hci0/hci0:1"),
            AudioTransportKind::Bluetooth
        );
        assert_eq!(
            classify_linux_sysfs_path("bluetooth"),
            AudioTransportKind::Bluetooth
        );
        assert_eq!(
            classify_linux_sysfs_path("/sys/devices/pci0000:00/usb1/1-2/sound/card1"),
            AudioTransportKind::Wired
        );

        let mixer = classify_linux_shared_mixer(None);
        assert!(!mixer.supports_exclusive);
        assert_eq!(mixer.transport_kind, AudioTransportKind::SystemMixer);
        assert_eq!(
            mixer.exclusive_unavailable_reason.as_deref(),
            Some(SYSTEM_MIXER_UNAVAILABLE_REASON)
        );

        let bt_aac = classify_linux_shared_mixer(Some(BluetoothCodec::Aac));
        assert!(!bt_aac.supports_exclusive);
        assert_eq!(bt_aac.transport_kind, AudioTransportKind::Bluetooth);
        assert_eq!(bt_aac.bluetooth_codec, Some(BluetoothCodec::Aac));
        assert!(
            bt_aac
                .exclusive_unavailable_reason
                .as_deref()
                .is_some_and(|r| r.contains("AAC"))
        );

        let bt_lossless_mixer = classify_linux_shared_mixer(Some(BluetoothCodec::AptxLossless));
        assert!(!bt_lossless_mixer.supports_exclusive);
        assert_eq!(
            bt_lossless_mixer.transport_kind,
            AudioTransportKind::Bluetooth
        );
        assert_eq!(
            bt_lossless_mixer.exclusive_unavailable_reason.as_deref(),
            Some(SYSTEM_MIXER_BT_LOSSLESS_REASON)
        );

        assert_eq!(extract_alsa_card_token("hw:2,0"), Some("2"));
        assert_eq!(
            extract_alsa_card_token("hw:Headphones,0"),
            Some("Headphones")
        );
        assert_eq!(extract_alsa_card_token("plughw:DAC,1"), Some("DAC"));
        assert_eq!(
            extract_alsa_card_token("iec958:CARD=BTHeadset,DEV=0"),
            Some("BTHeadset")
        );
        assert_eq!(extract_alsa_card_token("hdmi:card=PCH,DEV=0"), Some("PCH"));
        assert_eq!(extract_alsa_card_token("iec958:DEV=0"), None);
        assert_eq!(extract_alsa_card_token("default"), None);
        assert_eq!(extract_alsa_card_token("bluealsa:DEV=AA:BB"), None);
    }
}
