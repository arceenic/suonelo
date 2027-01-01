use crate::debug_log::{DebugLog, DebugLogVerbosity, LogCategory, LogStatus};
use crate::storage::Settings;
use serde_json::{Map, Value};

pub(super) fn record_settings_diff(log: &DebugLog, before: &Settings, after: &Settings) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let (Ok(Value::Object(old_map)), Ok(Value::Object(new_map))) =
        (serde_json::to_value(before), serde_json::to_value(after))
    else {
        return;
    };
    let mut fields = Map::new();
    for (key, new_val) in &new_map {
        if matches!(key.as_str(), "playerVolume" | "revision") {
            continue;
        }
        let old_val = old_map.get(key);
        if key == "tags" {
            diff_tags(&mut fields, old_val, Some(new_val));
            continue;
        }
        if old_val != Some(new_val) {
            fields.insert(
                key.clone(),
                Value::String(format!(
                    "{} -> {}",
                    compact(old_val),
                    compact(Some(new_val))
                )),
            );
        }
    }
    for (key, old_val) in &old_map {
        if matches!(key.as_str(), "playerVolume" | "revision" | "tags") {
            continue;
        }
        if !new_map.contains_key(key) {
            fields.insert(
                key.clone(),
                Value::String(format!("{} -> none", compact(Some(old_val)))),
            );
        }
    }
    if fields.is_empty() {
        return;
    }
    if log.allows(DebugLogVerbosity::Verbose) {
        fields.insert("revision".to_owned(), Value::from(after.revision));
    }
    log.record(
        LogStatus::Info,
        LogCategory::Settings,
        DebugLogVerbosity::Minimal,
        "Settings updated",
        None,
        Some(fields),
    );
}

fn diff_tags(fields: &mut Map<String, Value>, old_tags: Option<&Value>, new_tags: Option<&Value>) {
    let old_obj = old_tags.and_then(Value::as_object);
    let new_obj = new_tags.and_then(Value::as_object);
    if let Some(new_map) = new_obj {
        for (tag, new_val) in new_map {
            let old_val = old_obj.and_then(|m| m.get(tag));
            if old_val != Some(new_val) {
                fields.insert(
                    format!("tags.{tag}"),
                    Value::String(format!(
                        "{} -> {}",
                        compact(old_val),
                        compact(Some(new_val))
                    )),
                );
            }
        }
    }
    if let Some(old_map) = old_obj {
        for (tag, old_val) in old_map {
            if !new_obj.is_some_and(|m| m.contains_key(tag)) {
                fields.insert(
                    format!("tags.{tag}"),
                    Value::String(format!("{} -> none", compact(Some(old_val)))),
                );
            }
        }
    }
}

fn compact(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "none".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}
