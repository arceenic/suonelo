use super::{DateRangePreset, DebugLogExportFilter, LogRecord, LogStatus};
use serde_json::Value;
use std::io::{self, Write};

const HEADER_RULE: &str =
    "================================================================================";
const ENTRY_RULE: &str =
    "--------------------------------------------------------------------------------";

pub(super) fn format_utc_timestamp(ts_ms: u64) -> String {
    let secs = (ts_ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

// Howard Hinnant's civil_from_days algorithm (proleptic Gregorian calendar).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

pub(super) fn write_header(
    out: &mut impl Write,
    filter: &DebugLogExportFilter,
    now_ms: u64,
    app_version: &str,
    entry_count: u64,
    skipped_corrupt: u64,
) -> io::Result<()> {
    let date_label = date_filter_label(filter);
    let status_label = status_filter_label(filter);
    writeln!(out, "Suonelo Debug Log Export")?;
    writeln!(out, "Exported (UTC): {}", format_utc_timestamp(now_ms))?;
    writeln!(out, "App Version: {app_version}")?;
    writeln!(out, "Date Filter: {date_label}")?;
    writeln!(out, "Status Filter: {status_label}")?;
    writeln!(out, "Entries: {entry_count} (newest to oldest)")?;
    if skipped_corrupt > 0 {
        writeln!(out, "Skipped Corrupt Lines: {skipped_corrupt}")?;
    }
    writeln!(out, "{HEADER_RULE}")?;
    writeln!(out)
}

fn date_filter_label(filter: &DebugLogExportFilter) -> String {
    match filter.preset {
        DateRangePreset::AllTime => "All time".to_owned(),
        DateRangePreset::Last24Hours => "Last 24 hours".to_owned(),
        DateRangePreset::Last7Days => "Last 7 days".to_owned(),
        DateRangePreset::Last30Days => "Last 30 days".to_owned(),
        DateRangePreset::Custom => {
            let start = filter
                .start_ts_ms
                .map_or_else(|| "beginning".to_owned(), format_utc_timestamp);
            let end = filter
                .end_ts_ms
                .map_or_else(|| "now".to_owned(), format_utc_timestamp);
            format!("Custom ({start} to {end})")
        }
    }
}

fn status_filter_label(filter: &DebugLogExportFilter) -> String {
    let mut parts = Vec::new();
    if filter.include_info {
        parts.push("Info");
    }
    if filter.include_warning {
        parts.push("Warning");
    }
    if filter.include_error {
        parts.push("Error");
    }
    if parts.is_empty() {
        "None".to_owned()
    } else {
        parts.join(", ")
    }
}

pub(super) fn write_entry(out: &mut impl Write, record: &LogRecord) -> io::Result<()> {
    let status = match record.status {
        LogStatus::Info => "INFO",
        LogStatus::Warning => "WARNING",
        LogStatus::Error => "ERROR",
    };
    let category = format!("{:?}", record.category).to_ascii_uppercase();
    writeln!(
        out,
        "[{}] [{status}] [{category}] (v{})",
        format_utc_timestamp(record.ts_ms),
        sanitize_plain_text(&record.app_version)
    )?;
    writeln!(out, "Action: {}", sanitize_plain_text(&record.action))?;
    if let Some(summary) = &record.summary {
        write_labeled_text(out, "Summary", summary, 0)?;
    }
    if let Some(fields) = &record.fields {
        for (key, value) in fields {
            let label = format_field_label(key);
            if matches!(key.as_str(), "durationMs" | "duration_ms") && value.is_number() {
                writeln!(out, "{label}: {value} ms")?;
            } else {
                write_field_value(out, &label, value, 0)?;
            }
        }
    }
    writeln!(out, "{ENTRY_RULE}")?;
    writeln!(out)
}

fn write_field_value(
    out: &mut impl Write,
    label: &str,
    value: &Value,
    indent: usize,
) -> io::Result<()> {
    let pad = "  ".repeat(indent);
    match value {
        Value::Null => writeln!(out, "{pad}{label}: none"),
        Value::Bool(b) => writeln!(out, "{pad}{label}: {b}"),
        Value::Number(n) => writeln!(out, "{pad}{label}: {n}"),
        Value::String(s) => write_labeled_text(out, label, s, indent),
        Value::Object(map) if map.is_empty() => writeln!(out, "{pad}{label}: (empty)"),
        Value::Object(_) => {
            writeln!(out, "{pad}{label}:")?;
            write_plain_value(out, value, indent + 1)
        }
        Value::Array(items) if items.is_empty() => writeln!(out, "{pad}{label}: (none)"),
        Value::Array(_) => {
            writeln!(out, "{pad}{label}:")?;
            write_plain_value(out, value, indent + 1)
        }
    }
}

fn write_plain_value(out: &mut impl Write, value: &Value, indent: usize) -> io::Result<()> {
    let pad = "  ".repeat(indent);
    match value {
        Value::Object(map) if map.is_empty() => writeln!(out, "{pad}(empty)"),
        Value::Object(map) => {
            for (key, val) in map {
                write_field_value(out, &sanitize_plain_text(key), val, indent)?;
            }
            Ok(())
        }
        Value::Array(items) if items.is_empty() => writeln!(out, "{pad}(none)"),
        Value::Array(items) => write_plain_array(out, items, indent),
        Value::Null => writeln!(out, "{pad}none"),
        Value::Bool(b) => writeln!(out, "{pad}{b}"),
        Value::Number(n) => writeln!(out, "{pad}{n}"),
        Value::String(s) => {
            let clean = sanitize_plain_text(s);
            for line in clean.split('\n') {
                writeln!(out, "{pad}{line}")?;
            }
            Ok(())
        }
    }
}

fn write_plain_array(out: &mut impl Write, items: &[Value], indent: usize) -> io::Result<()> {
    let pad = "  ".repeat(indent);
    for item in items {
        match item {
            Value::Object(map) if !map.is_empty() => {
                let mut iter = map.iter();
                if let Some((first_k, first_v)) = iter.next() {
                    write!(out, "{pad}- ")?;
                    write_inline_pair(out, first_k, first_v, indent + 1)?;
                }
                for (k, v) in iter {
                    write_field_value(out, &sanitize_plain_text(k), v, indent + 1)?;
                }
            }
            Value::Object(_) => writeln!(out, "{pad}- (empty)")?,
            Value::Array(nested) if nested.is_empty() => writeln!(out, "{pad}- (none)")?,
            Value::Array(_) => {
                writeln!(out, "{pad}-")?;
                write_plain_value(out, item, indent + 1)?;
            }
            Value::Null => writeln!(out, "{pad}- none")?,
            Value::Bool(b) => writeln!(out, "{pad}- {b}")?,
            Value::Number(n) => writeln!(out, "{pad}- {n}")?,
            Value::String(s) => {
                let clean = sanitize_plain_text(s);
                let mut lines = clean.split('\n');
                if let Some(first) = lines.next() {
                    writeln!(out, "{pad}- {first}")?;
                }
                for rest in lines {
                    writeln!(out, "{pad}  {rest}")?;
                }
            }
        }
    }
    Ok(())
}

fn write_inline_pair(
    out: &mut impl Write,
    key: &str,
    value: &Value,
    next_indent: usize,
) -> io::Result<()> {
    let clean_key = sanitize_plain_text(key);
    match value {
        Value::Object(map) if map.is_empty() => writeln!(out, "{clean_key}: (empty)"),
        Value::Object(_) | Value::Array(_) => {
            writeln!(out, "{clean_key}:")?;
            write_plain_value(out, value, next_indent)
        }
        Value::Null => writeln!(out, "{clean_key}: none"),
        Value::Bool(b) => writeln!(out, "{clean_key}: {b}"),
        Value::Number(n) => writeln!(out, "{clean_key}: {n}"),
        Value::String(s) => {
            let clean = sanitize_plain_text(s);
            let mut lines = clean.split('\n');
            if let Some(first) = lines.next() {
                writeln!(out, "{clean_key}: {first}")?;
            }
            let cont = "  ".repeat(next_indent);
            for rest in lines {
                writeln!(out, "{cont}{rest}")?;
            }
            Ok(())
        }
    }
}

fn write_labeled_text(
    out: &mut impl Write,
    label: &str,
    text: &str,
    indent: usize,
) -> io::Result<()> {
    let pad = "  ".repeat(indent);
    let clean = sanitize_plain_text(text);
    let mut lines = clean.split('\n');
    if let Some(first) = lines.next() {
        writeln!(out, "{pad}{label}: {first}")?;
    } else {
        writeln!(out, "{pad}{label}:")?;
    }
    let cont = "  ".repeat(indent + 1);
    for rest in lines {
        writeln!(out, "{cont}{rest}")?;
    }
    Ok(())
}

fn sanitize_plain_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\t' || !ch.is_control() {
                ch
            } else {
                ' '
            }
        })
        .collect()
}

fn format_field_label(key: &str) -> String {
    match key {
        "method" => "Method".to_owned(),
        "endpoint" => "Endpoint".to_owned(),
        "statusCode" | "status_code" => "Status Code".to_owned(),
        "durationMs" | "duration_ms" => "Duration".to_owned(),
        "appId" | "app_id" => "App ID".to_owned(),
        "token" => "Token".to_owned(),
        "attempt" => "Attempt".to_owned(),
        "email" => "Email".to_owned(),
        "accountName" | "account_name" => "Account Name".to_owned(),
        "accessMode" | "access_mode" => "Access Mode".to_owned(),
        "response" => "Response".to_owned(),
        other => sanitize_plain_text(other),
    }
}
