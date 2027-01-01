use crate::debug_log::{DebugLog, DebugLogVerbosity, LogCategory, LogStatus};
use crate::player::dto::{LocalTrackEntry, SignalPathDto, SignalPathMode};
use serde_json::{Map, Value};

fn signal_path_label(mode: SignalPathMode) -> &'static str {
    match mode {
        SignalPathMode::Shared => "shared",
        SignalPathMode::BitPerfect => "bit_perfect",
        SignalPathMode::FallbackShared => "fallback_shared",
        SignalPathMode::ExclusiveUnverified => "exclusive_unverified",
        SignalPathMode::ConvertedExclusive => "converted_exclusive",
    }
}

pub(super) fn log_track_started(
    log: &DebugLog,
    track: &LocalTrackEntry,
    signal_path: &SignalPathDto,
    device_name: Option<&str>,
    gapless: bool,
) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let mut fields = Map::new();
    fields.insert("jobId".to_owned(), Value::from(track.job_id));
    fields.insert("fileId".to_owned(), Value::from(track.file_id));
    fields.insert("title".to_owned(), Value::String(track.title.clone()));
    fields.insert("artist".to_owned(), Value::String(track.artist.clone()));
    fields.insert("album".to_owned(), Value::String(track.album.clone()));
    if let Some(rate) = track.sample_rate {
        fields.insert("sampleRate".to_owned(), Value::from(rate));
    }
    if let Some(bits) = track.bit_depth {
        fields.insert("bitDepth".to_owned(), Value::from(bits));
    }
    fields.insert("isPreview".to_owned(), Value::Bool(track.is_preview));
    if let Some(session) = &signal_path.session {
        if let Some(id) = &session.device_id {
            fields.insert("deviceId".to_owned(), Value::String(id.clone()));
        }
        if let Some(name) = device_name {
            fields.insert("deviceName".to_owned(), Value::String(name.to_owned()));
        }
    }
    fields.insert(
        "signalPathMode".to_owned(),
        Value::String(signal_path_label(signal_path.mode).to_owned()),
    );
    if gapless {
        fields.insert("gapless".to_owned(), Value::Bool(true));
    }
    if log.allows(DebugLogVerbosity::Verbose) {
        insert_negotiation_details(&mut fields, signal_path);
    }
    log.record(
        LogStatus::Info,
        LogCategory::Playback,
        DebugLogVerbosity::Minimal,
        "Track playback started",
        Some(format!("{} — {}", track.artist, track.title)),
        Some(fields),
    );
}

fn insert_negotiation_details(fields: &mut Map<String, Value>, signal_path: &SignalPathDto) {
    if let Some(src) = &signal_path.source {
        fields.insert(
            "requestedSampleRate".to_owned(),
            Value::from(src.sample_rate),
        );
        fields.insert("channels".to_owned(), Value::from(src.channels));
    }
    if let Some(session) = &signal_path.session {
        if let Some(acc) = &session.accepted_format {
            fields.insert(
                "acceptedSampleRate".to_owned(),
                Value::from(acc.sample_rate),
            );
            fields.insert("acceptedBitDepth".to_owned(), Value::from(acc.valid_bits));
        }
        fields.insert(
            "fallbackToSystemDefault".to_owned(),
            Value::Bool(session.fallback_to_system_default),
        );
    }
}

pub(super) fn log_fallback_shared(
    log: &DebugLog,
    signal_path: &SignalPathDto,
    device_name: Option<&str>,
) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let mut fields = Map::new();
    if let Some(id) = signal_path
        .session
        .as_ref()
        .and_then(|s| s.device_id.as_deref())
    {
        fields.insert("deviceId".to_owned(), Value::String(id.to_owned()));
    }
    if let Some(name) = device_name {
        fields.insert("deviceName".to_owned(), Value::String(name.to_owned()));
    }
    log.record(
        LogStatus::Warning,
        LogCategory::Playback,
        DebugLogVerbosity::Minimal,
        "Audio output fell back to Shared mode",
        signal_path.fallback_reason.clone(),
        Some(fields),
    );
}

pub(super) fn log_track_ended(log: &DebugLog, track: Option<&LocalTrackEntry>, action: &str) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let fields = track.map(|t| {
        let mut m = Map::new();
        m.insert("jobId".to_owned(), Value::from(t.job_id));
        m.insert("fileId".to_owned(), Value::from(t.file_id));
        m.insert("title".to_owned(), Value::String(t.title.clone()));
        m.insert("artist".to_owned(), Value::String(t.artist.clone()));
        m
    });
    log.record(
        LogStatus::Info,
        LogCategory::Playback,
        DebugLogVerbosity::Minimal,
        action,
        track.map(|t| format!("{} — {}", t.artist, t.title)),
        fields,
    );
}

pub(super) fn log_underrun(log: &DebugLog, delta: u64, total: u64) {
    if !log.allows(DebugLogVerbosity::Standard) {
        return;
    }
    let mut fields = Map::new();
    fields.insert("newUnderruns".to_owned(), Value::from(delta));
    fields.insert("totalUnderruns".to_owned(), Value::from(total));
    log.record(
        LogStatus::Warning,
        LogCategory::Playback,
        DebugLogVerbosity::Standard,
        "Audio buffer underrun",
        Some(format!("Detected {delta} new audio buffer underrun(s).")),
        Some(fields),
    );
}

pub(super) fn log_output_event(
    log: &DebugLog,
    status: LogStatus,
    verbosity: DebugLogVerbosity,
    action: &str,
    summary: Option<String>,
) {
    log.record(
        status,
        LogCategory::Playback,
        verbosity,
        action,
        summary,
        None,
    );
}
