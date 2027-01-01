//! Linux BlueZ D-Bus A2DP codec inspection and sysfs Bluetooth card classification.

use crate::player::dto::{AudioTransportKind, BluetoothCodec};
use crate::player::output::classify::{
    classify_linux_sysfs_path, extract_alsa_card_token, parse_bluez_a2dp_codec,
};
use gio::glib::{Variant, VariantTy};
use std::fs;
use std::path::Path;

const BLUEZ_SERVICE: &str = "org.bluez";
const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
const MEDIA_TRANSPORT_IFACE: &str = "org.bluez.MediaTransport1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const A2DP_SINK_UUID: &str = "0000110b-0000-1000-8000-00805f9b34fb";
const DBUS_TIMEOUT_MS: i32 = 250;

/// Return `true` when the ALSA card index resolves through a kernel Bluetooth bus/subsystem path.
pub(super) fn card_is_bluetooth_sysfs(card_index: i32) -> bool {
    if card_index < 0 {
        return false;
    }
    let card_dir = format!("/sys/class/sound/card{card_index}/device");
    path_is_bluetooth(Path::new(&card_dir))
        || path_is_bluetooth(&Path::new(&card_dir).join("subsystem"))
}

/// Return `true` when an ALSA hardware identifier (`hw:`, `plughw:`, `iec958:`, `hdmi:`)
/// references a sysfs Bluetooth card.
pub(super) fn device_id_is_bluetooth_sysfs(device_id: &str) -> bool {
    let Some(card_token) = extract_alsa_card_token(device_id) else {
        return false;
    };
    if let Ok(index) = card_token.parse::<i32>() {
        return card_is_bluetooth_sysfs(index);
    }
    let Ok(entries) = fs::read_dir("/sys/class/sound") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(num_str) = name.to_str().and_then(|s| s.strip_prefix("card")) else {
            continue;
        };
        let Ok(index) = num_str.parse::<i32>() else {
            continue;
        };
        let id_path = entry.path().join("id");
        if fs::read_to_string(id_path).is_ok_and(|id| id.trim() == card_token) {
            return card_is_bluetooth_sysfs(index);
        }
    }
    false
}

fn path_is_bluetooth(path: &Path) -> bool {
    if let Ok(target) = fs::read_link(path)
        && classify_linux_sysfs_path(&target.to_string_lossy()) == AudioTransportKind::Bluetooth
    {
        return true;
    }
    fs::canonicalize(path).is_ok_and(|resolved| {
        classify_linux_sysfs_path(&resolved.to_string_lossy()) == AudioTransportKind::Bluetooth
    })
}

/// Query BlueZ over the system D-Bus for an active A2DP media transport or connected A2DP device.
pub(super) fn active_bluez_a2dp_codec() -> Option<BluetoothCodec> {
    let connection = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()?;
    let reply_type = VariantTy::new("(a{oa{sa{sv}}})").ok()?;
    let reply = connection
        .call_sync(
            Some(BLUEZ_SERVICE),
            "/",
            OBJECT_MANAGER_IFACE,
            "GetManagedObjects",
            None,
            Some(reply_type),
            gio::DBusCallFlags::NONE,
            DBUS_TIMEOUT_MS,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let objects = reply.try_child_value(0)?;
    extract_active_codec(&objects)
}

fn extract_active_codec(objects: &Variant) -> Option<BluetoothCodec> {
    let mut connected_a2dp = false;
    for idx in 0..objects.n_children() {
        let Some(entry) = objects.try_child_value(idx) else {
            continue;
        };
        let Some(ifaces) = entry.try_child_value(1) else {
            continue;
        };
        for iface_idx in 0..ifaces.n_children() {
            let Some(iface_entry) = ifaces.try_child_value(iface_idx) else {
                continue;
            };
            let Some(name_var) = iface_entry.try_child_value(0) else {
                continue;
            };
            let Some(iface_name) = name_var.str() else {
                continue;
            };
            let Some(props) = iface_entry.try_child_value(1) else {
                continue;
            };
            if iface_name == MEDIA_TRANSPORT_IFACE
                && let Some(codec) = parse_active_transport(&props)
            {
                return Some(codec);
            }
            if iface_name == DEVICE_IFACE && is_connected_a2dp_device(&props) {
                connected_a2dp = true;
            }
        }
    }
    connected_a2dp.then_some(BluetoothCodec::Unknown)
}

fn parse_active_transport(props: &Variant) -> Option<BluetoothCodec> {
    let state = dict_lookup(props, "State")?;
    if state.str() != Some("active") {
        return None;
    }
    let codec = dict_lookup(props, "Codec").and_then(|v| v.get::<u8>())?;
    let config = dict_lookup(props, "Configuration")
        .and_then(|v| v.fixed_array::<u8>().ok().map(<[u8]>::to_vec))
        .unwrap_or_default();
    Some(parse_bluez_a2dp_codec(codec, &config))
}

fn is_connected_a2dp_device(props: &Variant) -> bool {
    let connected = dict_lookup(props, "Connected")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false);
    if !connected {
        return false;
    }
    let Some(uuids) = dict_lookup(props, "UUIDs") else {
        return false;
    };
    (0..uuids.n_children()).any(|idx| {
        uuids
            .try_child_value(idx)
            .and_then(|v| v.str().map(|s| s.eq_ignore_ascii_case(A2DP_SINK_UUID)))
            .unwrap_or(false)
    })
}

fn dict_lookup(dict: &Variant, key: &str) -> Option<Variant> {
    for idx in 0..dict.n_children() {
        let entry = dict.try_child_value(idx)?;
        let entry_key = entry.try_child_value(0)?;
        if entry_key.str() == Some(key) {
            let boxed = entry.try_child_value(1)?;
            return boxed.as_variant();
        }
    }
    None
}
