use super::{
    encode,
    patch::validate_theme,
    settings::{MaxConnections, Settings, default_player_volume},
    unreadable_record,
};
use crate::error::{AppError, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value};

pub(super) fn load_and_repair_settings(db: &Connection) -> Result<(Settings, Vec<String>)> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE id=1", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(AppError::database)?;
    let Some(text) = raw else {
        return Ok((Settings::default(), Vec::new()));
    };
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|_| AppError::invalid("storage", "Saved settings are unreadable."))?;
    let mut repaired_fields = Vec::new();
    normalize_settings_value(&mut value, &mut repaired_fields)?;
    if repaired_fields.is_empty() {
        let settings = serde_json::from_value(value).map_err(|_| unreadable_record())?;
        return Ok((settings, Vec::new()));
    }
    let mut settings: Settings =
        serde_json::from_value(value.clone()).map_err(|_| unreadable_record())?;
    settings.revision = settings
        .revision
        .checked_add(1)
        .ok_or_else(|| AppError::invalid("settings", "Settings revision overflow."))?;
    // Keep unrelated fields from the saved profile when repairing one value.
    value["revision"] = Value::from(settings.revision);
    db.execute("UPDATE settings SET value=?1 WHERE id=1", [encode(&value)?])
        .map_err(AppError::database)?;
    Ok((settings, repaired_fields))
}

fn normalize_settings_value(value: &mut Value, repaired: &mut Vec<String>) -> Result<()> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| AppError::invalid("storage", "Saved settings must be an object."))?;
    if let Some(saved) = object.get_mut("maxConnections").filter(|v| v.is_number()) {
        let normalized = Value::from(MaxConnections::normalize_count(saved));
        if *saved != normalized {
            *saved = normalized;
            repaired.push("maxConnections".to_owned());
        }
    }
    normalize_theme_fields(object, repaired);
    normalize_general_fields(object, repaired);
    normalize_debug_fields(object, repaired);
    normalize_player_fields(object, repaired);
    Ok(())
}

fn normalize_theme_fields(object: &mut Map<String, Value>, repaired: &mut Vec<String>) {
    if let Some(saved) = object.get("theme") {
        if saved
            .as_str()
            .is_none_or(|theme| validate_theme(theme.to_owned()).is_err())
        {
            object.insert("theme".into(), Value::String("Suonelo".into()));
            repaired.push("theme".to_owned());
        }
        object.remove("lightTheme");
        object.remove("darkTheme");
    } else {
        for field in ["lightTheme", "darkTheme"] {
            if object.get(field).is_some_and(|saved| {
                saved
                    .as_str()
                    .is_none_or(|theme| validate_theme(theme.to_owned()).is_err())
            }) {
                object.remove(field);
            }
        }
    }
}

fn normalize_general_fields(object: &mut Map<String, Value>, repaired: &mut Vec<String>) {
    if let Some(saved) = object.get("defaultHome")
        && !matches!(saved.as_str(), Some("downloads" | "explore"))
    {
        object.insert("defaultHome".into(), Value::String("downloads".into()));
        repaired.push("defaultHome".to_owned());
    }
    if let Some(saved) = object.get("confirmExitOnPending")
        && !saved.is_boolean()
    {
        object.insert("confirmExitOnPending".into(), Value::Bool(true));
        repaired.push("confirmExitOnPending".to_owned());
    }
    if let Some(saved) = object.get("prefetchExplore")
        && !saved.is_boolean()
    {
        object.insert("prefetchExplore".into(), Value::Bool(false));
        repaired.push("prefetchExplore".to_owned());
    }
}

fn normalize_debug_fields(object: &mut Map<String, Value>, repaired: &mut Vec<String>) {
    if let Some(saved) = object.get("debugLoggingEnabled")
        && !saved.is_boolean()
    {
        object.insert("debugLoggingEnabled".into(), Value::Bool(false));
        repaired.push("debugLoggingEnabled".to_owned());
    }
    if let Some(saved) = object.get("debugLoggingVerbosity")
        && !matches!(saved.as_str(), Some("minimal" | "standard" | "verbose"))
    {
        object.insert(
            "debugLoggingVerbosity".into(),
            Value::String("minimal".into()),
        );
        repaired.push("debugLoggingVerbosity".to_owned());
    }
}

fn normalize_player_fields(object: &mut Map<String, Value>, repaired: &mut Vec<String>) {
    if let Some(saved) = object.get("bitPerfectMode")
        && !saved.is_boolean()
    {
        object.insert("bitPerfectMode".into(), Value::Bool(false));
        repaired.push("bitPerfectMode".to_owned());
    }
    if let Some(saved) = object.get("audioOutputDevice") {
        let invalid = match saved {
            Value::Null => false,
            Value::String(s) => s.trim().is_empty(),
            _ => true,
        };
        if invalid {
            object.remove("audioOutputDevice");
            repaired.push("audioOutputDevice".to_owned());
        }
    }
    let has_device = object
        .get("audioOutputDevice")
        .is_some_and(|v| matches!(v, Value::String(s) if !s.trim().is_empty()));
    if let Some(saved) = object.get("audioOutputDeviceName") {
        let invalid = !has_device
            || match saved {
                Value::Null => false,
                Value::String(s) => s.trim().is_empty(),
                _ => true,
            };
        if invalid {
            object.remove("audioOutputDeviceName");
            repaired.push("audioOutputDeviceName".to_owned());
        }
    }
    if let Some(saved) = object.get("audioOutputDeviceTransport") {
        let invalid = !has_device
            || (!saved.is_null()
                && serde_json::from_value::<crate::player::dto::AudioTransportKind>(saved.clone())
                    .is_err());
        if invalid {
            object.remove("audioOutputDeviceTransport");
            repaired.push("audioOutputDeviceTransport".to_owned());
        }
    }
    if let Some(saved) = object.get("playerVolume") {
        let valid = saved
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|raw| (raw, (raw as f32).clamp(0.0, 1.0)));
        match valid {
            Some((raw, clamped)) if (f64::from(clamped) - raw).abs() <= 1e-6 => {}
            Some((_, clamped)) => {
                object.insert("playerVolume".into(), serde_json::json!(clamped));
                repaired.push("playerVolume".to_owned());
            }
            None => {
                object.insert(
                    "playerVolume".into(),
                    serde_json::json!(default_player_volume()),
                );
                repaired.push("playerVolume".to_owned());
            }
        }
    }
}
