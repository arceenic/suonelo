use super::{
    DateRangePreset, DebugLog, DebugLogConfig, DebugLogExportFilter, DebugLogVerbosity,
    LogCategory, LogRecord, LogStatus, export, redact, versioning,
};
use serde_json::json;
use std::{fs, io::Write, path::Path};

fn sample_record(ts_ms: u64, version: &str, status: LogStatus, action: &str) -> LogRecord {
    LogRecord {
        schema: 1,
        ts_ms,
        app_version: version.to_owned(),
        status,
        category: LogCategory::Api,
        verbosity: DebugLogVerbosity::Minimal,
        action: action.to_owned(),
        summary: None,
        fields: None,
    }
}

fn write_jsonl(path: &Path, records: &[LogRecord]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut file = fs::File::create(path).unwrap();
    for rec in records {
        serde_json::to_writer(&mut file, rec).unwrap();
        file.write_all(b"\n").unwrap();
    }
}

fn all_statuses_filter(preset: DateRangePreset) -> DebugLogExportFilter {
    DebugLogExportFilter {
        preset,
        start_ts_ms: None,
        end_ts_ms: None,
        include_info: true,
        include_warning: true,
        include_error: true,
    }
}

#[test]
fn disabled_default_is_lazy_and_drops_pre_mount_events() {
    let dir = tempfile::tempdir().unwrap();
    let log = DebugLog::new();
    log.record(
        LogStatus::Error,
        LogCategory::System,
        DebugLogVerbosity::Minimal,
        "Pre-mount event",
        None,
        None,
    );
    assert!(!log.is_mounted());
    assert!(!log.allows(DebugLogVerbosity::Minimal));

    log.mount(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: false,
            verbosity: DebugLogVerbosity::Minimal,
        },
    );
    log.record(
        LogStatus::Info,
        LogCategory::Api,
        DebugLogVerbosity::Minimal,
        "Should be ignored while disabled",
        None,
        None,
    );
    log.flush_blocking();
    assert!(!dir.path().join("logs").exists());
    assert!(!log.status().has_entries);
}

#[test]
fn redaction_preserves_identity_masks_tokens_and_redacts_secrets_and_signed_urls() {
    assert_eq!(redact::mask_preview("95009696304128"), "9500\u{2026}4128");
    assert_eq!(redact::mask_preview("short1234"), "***");
    assert_eq!(
        redact::redact_url_host_only("https://streaming-qobuz-hd.qobuz.com/file?uid=1&e=123&h=abc"),
        "streaming-qobuz-hd.qobuz.com/[REDACTED]"
    );

    let big_title = "A".repeat(70_000);
    let synthetic_key = format!("{} {}", "-----BEGIN", "PRIVATE KEY-----");
    let raw = json!({
        "email": "listener@example.com",
        "firstname": "Jane",
        "lastname": "Doe",
        "login": "janedoe",
        "display_name": "Jane Doe",
        "app_id": "95009696304128",
        "user_auth_token": "ab12cdef89ef",
        "token": "short",
        "app_secret": "super-secret-seed",
        "private_key": synthetic_key,
        "password": "hunter2",
        "code": "oauth-code-xyz",
        "httpCode": 400,
        "code_verifier": "pkce-verifier",
        "state": "csrf-state",
        "request_sig": "deadbeef",
        "request_ts": 1735000000,
        "device_manufacturer_id": "dev-12345",
        "billing": { "street": "123 Secret St" },
        "payment": { "card": "4111-1111" },
        "subscription": { "offer": "Studio", "billing": { "iban": "DE00" } },
        "credential": {
            "label": "Studio",
            "parameters": { "lossless_streaming": true }
        },
        "url": "https://streaming-qobuz-std.qobuz.com/track/1?e=99&h=sig&md5=xyz",
        "akamai": "https://edge.akamaized.net/audio/track.flac?hdnts=123&hmac=abc",
        "lyrics_url": "https://lyrics.example.com/v1/abc?sig=secret",
        "artwork": "https://static.qobuz.com/images/cover.jpg?app_id=95009696304128&size=600",
        "big": big_title,
        "statusCode": 200,
        "nestedError": { "code": 404 }
    });
    let clean = redact::sanitize_json_value(&raw);
    assert_eq!(clean["email"], "listener@example.com");
    assert_eq!(clean["firstname"], "Jane");
    assert_eq!(clean["lastname"], "Doe");
    assert_eq!(clean["login"], "janedoe");
    assert_eq!(clean["display_name"], "Jane Doe");
    assert_eq!(clean["credential"]["label"], "Studio");
    assert_eq!(
        clean["credential"]["parameters"]["lossless_streaming"],
        true
    );
    assert_eq!(clean["subscription"]["offer"], "Studio");
    assert_eq!(clean["subscription"]["billing"], "[REDACTED]");
    assert_eq!(clean["app_id"], "9500\u{2026}4128");
    assert_eq!(clean["user_auth_token"], "ab12\u{2026}89ef");
    assert_eq!(clean["token"], "***");
    for secret_key in [
        "app_secret",
        "private_key",
        "password",
        "code",
        "code_verifier",
        "state",
        "request_sig",
        "request_ts",
        "device_manufacturer_id",
        "billing",
        "payment",
    ] {
        assert_eq!(clean[secret_key], "[REDACTED]", "key {secret_key}");
    }
    assert_eq!(clean["nestedError"]["code"], 404);
    assert_eq!(clean["url"], "streaming-qobuz-std.qobuz.com/[REDACTED]");
    assert_eq!(clean["akamai"], "edge.akamaized.net/[REDACTED]");
    assert_eq!(clean["lyrics_url"], "lyrics.example.com/[REDACTED]");
    assert_eq!(
        clean["artwork"],
        "https://static.qobuz.com/images/cover.jpg?size=600"
    );
    assert_eq!(clean["big"].as_str().unwrap().len(), 70_000);

    let mut deep = json!("leaf");
    for _ in 0..40 {
        deep = json!({ "n": deep });
    }
    let deep_clean = redact::sanitize_json_value(&deep);
    assert!(deep_clean.to_string().contains("[max depth reached]"));
}

#[test]
fn upgrade_backup_carries_forward_and_skips_same_or_downgrade() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let master = logs.join("suonelo.jsonl");
    write_jsonl(
        &master,
        &[sample_record(1000, "1.0.15", LogStatus::Info, "Old")],
    );

    // Missing .version self-heals from the last valid entry and backs up even while OFF.
    let log = DebugLog::new();
    log.mount_with_version(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: false,
            verbosity: DebugLogVerbosity::Minimal,
        },
        "1.0.16",
    );
    let backup = logs.join("backups/suonelo-v1.0.15.jsonl");
    assert!(backup.is_file());
    assert!(fs::read_to_string(&master).unwrap().contains("Old"));
    assert_eq!(fs::read_to_string(logs.join(".version")).unwrap(), "1.0.16");

    // Same version and downgrade do not create additional backups.
    log.mount_with_version(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: true,
            verbosity: DebugLogVerbosity::Minimal,
        },
        "1.0.16",
    );
    log.mount_with_version(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: true,
            verbosity: DebugLogVerbosity::Minimal,
        },
        "1.0.15",
    );
    assert_eq!(log.status().backup_count, 1);

    // Colliding backup filename receives -2 suffix when upgrading again.
    fs::write(logs.join(".version"), "1.0.15").unwrap();
    log.mount_with_version(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: true,
            verbosity: DebugLogVerbosity::Minimal,
        },
        "1.0.17",
    );
    assert!(logs.join("backups/suonelo-v1.0.15-2.jsonl").is_file());
    assert!(
        fs::read_to_string(&master)
            .unwrap()
            .contains("Suonelo upgraded from v1.0.15 to v1.0.17")
    );
}

#[test]
fn relocation_merges_chronologically_deduplicates_lines_and_backups() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let r1 = sample_record(100, "1.0.15", LogStatus::Info, "First");
    let r2 = sample_record(200, "1.0.15", LogStatus::Warning, "Shared");
    let r3 = sample_record(300, "1.0.16", LogStatus::Error, "Third");

    write_jsonl(&src.path().join("logs/suonelo.jsonl"), &[r1, r2.clone()]);
    write_jsonl(&dst.path().join("logs/suonelo.jsonl"), &[r2, r3]);
    fs::write(src.path().join("logs/.version"), "1.0.16").unwrap();
    fs::write(dst.path().join("logs/.version"), "1.0.15").unwrap();
    fs::create_dir_all(src.path().join("logs/backups")).unwrap();
    fs::create_dir_all(dst.path().join("logs/backups")).unwrap();
    fs::write(
        src.path().join("logs/backups/suonelo-v1.0.14.jsonl"),
        "same\n",
    )
    .unwrap();
    fs::write(
        dst.path().join("logs/backups/suonelo-v1.0.14.jsonl"),
        "same\n",
    )
    .unwrap();
    fs::write(
        src.path().join("logs/backups/suonelo-v1.0.15.jsonl"),
        "src-diff\n",
    )
    .unwrap();
    fs::write(
        dst.path().join("logs/backups/suonelo-v1.0.15.jsonl"),
        "dst-diff\n",
    )
    .unwrap();

    versioning::relocate_logs(src.path(), dst.path()).unwrap();

    let merged = fs::read_to_string(dst.path().join("logs/suonelo.jsonl")).unwrap();
    let lines: Vec<&str> = merged.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("First"));
    assert!(lines[1].contains("Shared"));
    assert!(lines[2].contains("Third"));
    assert_eq!(
        fs::read_to_string(dst.path().join("logs/.version")).unwrap(),
        "1.0.16"
    );
    assert!(
        dst.path()
            .join("logs/backups/suonelo-v1.0.15-2.jsonl")
            .is_file()
    );
    assert!(
        !dst.path()
            .join("logs/backups/suonelo-v1.0.14-2.jsonl")
            .exists()
    );
    let has_pre_relocate = fs::read_dir(dst.path().join("logs/backups"))
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("suonelo-pre-relocate-")
        });
    assert!(has_pre_relocate);
}

#[test]
fn clear_preserves_backups_and_disable_after_clear_stays_empty() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(logs.join("backups")).unwrap();
    fs::write(logs.join("backups/suonelo-v1.0.14.jsonl"), "keep\n").unwrap();
    fs::write(logs.join(".version"), "1.0.15").unwrap();

    let log = DebugLog::new();
    log.mount(
        dir.path().to_path_buf(),
        DebugLogConfig {
            enabled: true,
            verbosity: DebugLogVerbosity::Standard,
        },
    );
    log.record(
        LogStatus::Info,
        LogCategory::Settings,
        DebugLogVerbosity::Minimal,
        "Saved setting",
        None,
        None,
    );
    let cleared = log.clear_master().unwrap();
    assert!(!cleared.has_entries);
    assert_eq!(cleared.backup_count, 1);
    assert!(logs.join(".version").is_file());

    // Disabling right after clearing leaves master log empty.
    log.set_config(DebugLogConfig {
        enabled: false,
        verbosity: DebugLogVerbosity::Standard,
    });
    log.flush_blocking();
    assert!(!logs.join("suonelo.jsonl").exists());

    // Re-enabling writes an entry; disabling with entries writes final notice.
    log.set_config(DebugLogConfig {
        enabled: true,
        verbosity: DebugLogVerbosity::Minimal,
    });
    log.set_config(DebugLogConfig {
        enabled: false,
        verbosity: DebugLogVerbosity::Minimal,
    });
    log.flush_blocking();
    let text = fs::read_to_string(logs.join("suonelo.jsonl")).unwrap();
    assert!(text.contains("Debug logging enabled (verbosity: minimal)"));
    assert!(text.contains("Debug logging disabled"));
}

#[test]
fn export_formats_newest_first_utc_plain_text_and_skips_corrupt_tail() {
    assert_eq!(export::format_utc_timestamp(0), "1970-01-01 00:00:00 UTC");
    assert_eq!(
        export::format_utc_timestamp(1_709_251_199_000),
        "2024-02-29 23:59:59 UTC"
    );
    assert_eq!(
        export::format_utc_timestamp(1_798_212_642_000),
        "2026-12-25 15:30:42 UTC"
    );

    let dir = tempfile::tempdir().unwrap();
    let master = dir.path().join("logs/suonelo.jsonl");
    let mut rec_new = sample_record(1_798_212_642_000, "1.0.15", LogStatus::Error, "Newest");
    rec_new.fields = Some(
        json!({
            "method": "GET",
            "durationMs": 42,
            "response": {
                "title": "Random Access Memories",
                "tracks": [{ "track_number": 1, "title": "Give Life Back to Music" }],
                "emptyObj": {},
                "emptyArr": [],
                "nullable": null
            }
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let rec_old = sample_record(1_798_126_242_000, "1.0.15", LogStatus::Info, "Oldest");
    write_jsonl(&master, &[rec_old, rec_new]);
    let mut f = fs::OpenOptions::new().append(true).open(&master).unwrap();
    f.write_all(b"{\"schema\":1,\"truncated\n").unwrap();

    let bad_custom = DebugLogExportFilter {
        preset: DateRangePreset::Custom,
        start_ts_ms: Some(200),
        end_ts_ms: Some(100),
        include_info: true,
        include_warning: true,
        include_error: true,
    };
    assert!(export::count_matching(&master, &bad_custom, 1_798_212_642_000).is_err());

    let filter = all_statuses_filter(DateRangePreset::AllTime);
    let count = export::count_matching(&master, &filter, 1_798_212_642_000).unwrap();
    assert_eq!(count.matching_count, 2);
    assert_eq!(count.skipped_corrupt_lines, 1);

    let out_path = dir.path().join("report.txt");
    let exported =
        export::export_to_txt(&master, &filter, &out_path, 1_798_212_642_000, "1.0.15").unwrap();
    assert_eq!(exported.exported_count, 2);

    let body = fs::read_to_string(&out_path).unwrap();
    let newest_pos = body.find("Action: Newest").unwrap();
    let oldest_pos = body.find("Action: Oldest").unwrap();
    assert!(newest_pos < oldest_pos);
    assert!(body.contains("Skipped Corrupt Lines: 1"));
    assert!(body.contains("Duration: 42 ms"));
    assert!(body.contains("- title: Give Life Back to Music"));
    assert!(body.contains("track_number: 1"));
    assert!(body.contains("emptyObj: (empty)"));
    assert!(body.contains("emptyArr: (none)"));
    assert!(body.contains("nullable: none"));
    let resp_section = body
        .split("Response:")
        .nth(1)
        .unwrap()
        .split("---")
        .next()
        .unwrap();
    for ch in ['{', '}', '[', ']'] {
        assert!(!resp_section.contains(ch), "unexpected JSON char {ch}");
    }
}
