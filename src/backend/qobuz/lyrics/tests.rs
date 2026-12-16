use super::*;
use serde_json::json;

#[test]
fn converts_qobuz_line_timings_to_lrc() {
    let doc: QobuzLyricsDocumentWire = serde_json::from_value(json!({
        "original": { "type": "lsync", "lines": [
            {"line": "First line", "start": 0}, {"line": "Second line", "start": 69_123}
        ] }
    }))
    .unwrap();
    let lyrics = qobuz_document(doc).unwrap();
    assert!(lyrics.timed);
    assert_eq!(lyrics.text, "[00:00.00]First line\n[01:09.12]Second line");
    assert_eq!(lyrics.source, LyricsSource::Qobuz);
}

#[test]
fn incomplete_timings_preserve_the_entire_lyric_as_plain_text() {
    let doc: QobuzLyricsDocumentWire = serde_json::from_value(json!({
        "original": { "type": "lsync", "lines": [
            {"line": "First line"}, {"line": "Second line", "start": 69_123}
        ] }
    }))
    .unwrap();
    let lyrics = qobuz_document(doc).unwrap();
    assert!(!lyrics.timed);
    assert_eq!(lyrics.text, "First line\nSecond line");
}

#[test]
fn lrclib_prioritizes_nonblank_timed_lyrics() {
    let synced: LrclibResponseWire =
        serde_json::from_value(json!({"syncedLyrics": "[00:00.00]Here", "plainLyrics": "Here"}))
            .unwrap();
    let lyrics = lyric_fields(synced, LyricsSource::Lrclib).unwrap();
    assert!(lyrics.timed);
    assert_eq!(lyrics.text, "[00:00.00]Here");

    let plain: LrclibResponseWire =
        serde_json::from_value(json!({"syncedLyrics": "   ", "plainLyrics": "Here"})).unwrap();
    let lyrics = lyric_fields(plain, LyricsSource::Lrclib).unwrap();
    assert!(!lyrics.timed);
    assert_eq!(lyrics.text, "Here");
}

#[test]
fn parse_lrc_supports_bom_crlf_formats_multi_tags_and_offset() {
    let input = "\u{FEFF}[ar:Artist]\r\n[ti:Title]\r\n[offset:+250]\r\n[00:12.34]First\r\n[01:02.345]Second\r\n[02:00]Third\r\n[00:30.00][01:30.00]Chorus\r\n";
    let (timed, lines) = parse_lrc(input);
    assert!(timed);
    assert_eq!(
        lines,
        vec![
            LyricsLine {
                start_ms: Some(12_590),
                text: "First".into()
            },
            LyricsLine {
                start_ms: Some(30_250),
                text: "Chorus".into()
            },
            LyricsLine {
                start_ms: Some(62_595),
                text: "Second".into()
            },
            LyricsLine {
                start_ms: Some(90_250),
                text: "Chorus".into()
            },
            LyricsLine {
                start_ms: Some(120_250),
                text: "Third".into()
            },
        ]
    );
}

#[test]
fn parse_lrc_clamps_negative_offset_and_falls_back_to_untimed() {
    let (timed, lines) = parse_lrc("[offset:-5000]\n[00:02.00]Intro\n[00:10.00]");
    assert!(timed);
    assert_eq!(
        lines,
        vec![LyricsLine {
            start_ms: Some(0),
            text: "Intro".into()
        }]
    );

    let (timed, lines) = parse_lrc("[ar:Artist]\r\n\r\n[Chorus]\r\nLine one\r\nLine two\r\n");
    assert!(!timed);
    assert_eq!(
        lines,
        vec![
            LyricsLine {
                start_ms: None,
                text: "[Chorus]".into()
            },
            LyricsLine {
                start_ms: None,
                text: "Line one".into()
            },
            LyricsLine {
                start_ms: None,
                text: "Line two".into()
            },
        ]
    );

    assert_eq!(parse_lrc("[ar:OnlyMetadata]\n   \n"), (false, Vec::new()));
}

#[test]
fn parse_lrc_handles_standalone_cr_invalid_timestamps_and_overflow_safely() {
    let (timed, lines) = parse_lrc("[00:75.00]Bad seconds\r[00:01.5]Half second");
    assert!(timed);
    assert_eq!(
        lines,
        vec![LyricsLine {
            start_ms: Some(1_500),
            text: "Half second".into()
        }]
    );

    let (timed, lines) = parse_lrc("[99999999999999999999:00]Overflow\r[00:75]Out of range");
    assert!(!timed);
    assert_eq!(
        lines,
        vec![
            LyricsLine {
                start_ms: None,
                text: "[99999999999999999999:00]Overflow".into()
            },
            LyricsLine {
                start_ms: None,
                text: "[00:75]Out of range".into()
            },
        ]
    );
}
