use super::*;
use serde_json::json;

#[test]
fn advanced_catalog_keeps_raw_identity_exports_and_sensitive_filters() {
    let track = ResolvedTrack {
        id: "3".into(), title: "Song".into(), album_id: "album42".into(), disc: 1, number: 3, unavailable: None,
        track: json!({"title": "Song", "user_token": "secret", "signed_url": "https://example.invalid/signed", "audio_info": {"replaygain_track_gain": -5.0}}),
        album: json!({"title": "Album", "genre": {"name": "Electronic"}, "release_date_original": "2026-01-01"}).into(),
    };
    let catalog = catalog_track(&track);
    let raw = catalog
        .iter()
        .find(|field| field.id == "album/genre/name")
        .unwrap();
    assert_eq!(raw.label, "Genre / Name");
    assert_eq!(raw.group, Some("album"));
    assert_eq!(raw.raw_path.as_deref(), Some("album/genre/name"));
    assert_eq!(raw.export_tag.as_deref(), Some("QOBUZ:album/genre/name"));
    assert!(!raw.default_enabled);
    assert!(
        catalog
            .iter()
            .filter(|field| field.id.contains('/'))
            .all(|field| !field.id.contains("token") && !field.id.contains("url"))
    );
    let mut options = OutputOptions::default();
    for id in ["qobuzAlbumId", "qobuzTrackId"] {
        let field = STANDARD.iter().find(|field| field.id == id).unwrap();
        assert!(
            catalog
                .iter()
                .find(|field| field.id == id)
                .unwrap()
                .default_enabled
        );
        assert!(enabled(&options, field));
        options.tags.insert(id.into(), false);
        assert!(!enabled(&options, field));
    }
    assert!(!custom_tags(&track, &options).contains_key("QOBUZ:album/genre/name"));
    options.tags.insert("album/genre/name".into(), true);
    assert_eq!(
        custom_tags(&track, &options)["QOBUZ:album/genre/name"],
        ["Electronic"]
    );
    options.tags.insert("album/genre/name".into(), false);
    assert!(!custom_tags(&track, &options).contains_key("QOBUZ:album/genre/name"));
    assert!(
        catalog
            .iter()
            .find(|field| field.id == "genre")
            .unwrap()
            .raw_path
            .is_none()
    );
}

#[test]
fn standard_values_and_write_tags_include_album_version_when_present() {
    let dir = tempfile::tempdir().unwrap();
    let options = OutputOptions::default();

    let versioned_track = ResolvedTrack {
        id: "10".into(),
        title: "Song".into(),
        album_id: "album10".into(),
        disc: 1,
        number: 1,
        track: json!({"title": "Song"}),
        album: json!({
            "title": "Moonlight",
            "version": "Deluxe Edition",
            "artist": {"name": "Aster Vale"},
            "media_count": 1
        })
        .into(),
        unavailable: None,
    };
    let plain_track = ResolvedTrack {
        album: json!({
            "title": "Moonlight",
            "version": null,
            "artist": {"name": "Aster Vale"},
            "media_count": 1
        })
        .into(),
        ..versioned_track.clone()
    };

    assert_eq!(
        standard_values(&versioned_track)["album"],
        ["Moonlight (Deluxe Edition)"]
    );
    assert_eq!(standard_values(&plain_track)["album"], ["Moonlight"]);

    let flac_fixture = include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac");
    let flac_versioned = dir.path().join("versioned.flac");
    let flac_plain = dir.path().join("plain.flac");
    std::fs::write(&flac_versioned, flac_fixture).unwrap();
    std::fs::write(&flac_plain, flac_fixture).unwrap();

    write_tags(
        &flac_versioned,
        AudioFormat::Flac,
        &versioned_track,
        &options,
        None,
        None,
    )
    .unwrap();
    write_tags(
        &flac_plain,
        AudioFormat::Flac,
        &plain_track,
        &options,
        None,
        None,
    )
    .unwrap();

    let flac_v = FlacFile::read_from(
        &mut File::open(&flac_versioned).unwrap(),
        ParseOptions::new(),
    )
    .unwrap();
    assert_eq!(
        flac_v.vorbis_comments().unwrap().get("ALBUM"),
        Some("Moonlight (Deluxe Edition)")
    );
    let flac_p =
        FlacFile::read_from(&mut File::open(&flac_plain).unwrap(), ParseOptions::new()).unwrap();
    assert_eq!(
        flac_p.vorbis_comments().unwrap().get("ALBUM"),
        Some("Moonlight")
    );

    let mut mp3_frame = vec![0_u8; 417];
    mp3_frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    let mp3_bytes = mp3_frame.repeat(10);
    let mp3_versioned = dir.path().join("versioned.mp3");
    let mp3_plain = dir.path().join("plain.mp3");
    std::fs::write(&mp3_versioned, &mp3_bytes).unwrap();
    std::fs::write(&mp3_plain, &mp3_bytes).unwrap();

    write_tags(
        &mp3_versioned,
        AudioFormat::Mp3,
        &versioned_track,
        &options,
        None,
        None,
    )
    .unwrap();
    write_tags(
        &mp3_plain,
        AudioFormat::Mp3,
        &plain_track,
        &options,
        None,
        None,
    )
    .unwrap();

    let mp3_v = MpegFile::read_from(
        &mut File::open(&mp3_versioned).unwrap(),
        ParseOptions::new(),
    )
    .unwrap();
    assert_eq!(
        mp3_v
            .id3v2()
            .unwrap()
            .get_text(&FrameId::Valid(Cow::Borrowed("TALB"))),
        Some("Moonlight (Deluxe Edition)")
    );
    let mp3_p =
        MpegFile::read_from(&mut File::open(&mp3_plain).unwrap(), ParseOptions::new()).unwrap();
    assert_eq!(
        mp3_p
            .id3v2()
            .unwrap()
            .get_text(&FrameId::Valid(Cow::Borrowed("TALB"))),
        Some("Moonlight")
    );
}

fn minimal_mp3_bytes() -> Vec<u8> {
    let mut frame = vec![0_u8; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    frame.repeat(10)
}

#[test]
fn read_local_lyrics_handles_sidecars_embedded_tags_and_security_limits() {
    let dir = tempfile::tempdir().unwrap();
    let flac_fixture = include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac");
    let flac_path = dir.path().join("song.flac");
    std::fs::write(&flac_path, flac_fixture).unwrap();

    assert_eq!(read_local_lyrics(&flac_path, None).unwrap(), None);

    embed_lyrics_in_place(&flac_path, "[00:05.00]Embedded FLAC line").unwrap();
    assert_eq!(
        read_local_lyrics(&flac_path, None).unwrap(),
        Some(("[00:05.00]Embedded FLAC line".into(), true))
    );

    let txt_sidecar = dir.path().join("song.txt");
    std::fs::write(&txt_sidecar, "Plain text sidecar\nSecond line").unwrap();
    assert_eq!(
        read_local_lyrics(&flac_path, None).unwrap(),
        Some(("Plain text sidecar\nSecond line".into(), false))
    );

    let lrc_sidecar = dir.path().join("song.lrc");
    std::fs::write(&lrc_sidecar, "[00:01.00]Timed LRC sidecar").unwrap();
    assert_eq!(
        read_local_lyrics(&flac_path, None).unwrap(),
        Some(("[00:01.00]Timed LRC sidecar".into(), true))
    );

    let custom_sidecar = dir.path().join("custom.txt");
    std::fs::write(&custom_sidecar, "Explicit sidecar path").unwrap();
    assert_eq!(
        read_local_lyrics(&flac_path, Some(&custom_sidecar)).unwrap(),
        Some(("Explicit sidecar path".into(), false))
    );

    let oversized = vec![b'a'; 1024 * 1024 + 1];
    std::fs::write(&lrc_sidecar, oversized).unwrap();
    let err = read_local_lyrics(&flac_path, None).unwrap_err();
    assert_eq!(err.code, "lyrics_too_large");

    std::fs::remove_file(&lrc_sidecar).unwrap();
    std::fs::create_dir(&lrc_sidecar).unwrap();
    let err = read_local_lyrics(&flac_path, None).unwrap_err();
    assert_eq!(err.code, "lyrics_unsafe");
    std::fs::remove_dir(&lrc_sidecar).unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&custom_sidecar, &lrc_sidecar).unwrap();
        let err = read_local_lyrics(&flac_path, None).unwrap_err();
        assert_eq!(err.code, "lyrics_unsafe");
    }
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file(&custom_sidecar, &lrc_sidecar).is_ok() {
        let err = read_local_lyrics(&flac_path, None).unwrap_err();
        assert_eq!(err.code, "lyrics_unsafe");
    }
}

#[test]
fn embed_lyrics_in_place_updates_flac_and_mp3_atomically_and_preserves_flac_md5() {
    let dir = tempfile::tempdir().unwrap();
    let flac_fixture = include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac");
    let flac_path = dir.path().join("atomic.flac");
    std::fs::write(&flac_path, flac_fixture).unwrap();

    let orig_info = lyrics::read_flac_streaminfo_payload(&flac_path).unwrap();
    embed_lyrics_in_place(&flac_path, "[00:10.00]First\n[00:20.00]Second").unwrap();
    let new_info = lyrics::read_flac_streaminfo_payload(&flac_path).unwrap();
    assert_eq!(orig_info, new_info);
    super::super::codec::verify_sync(&flac_path).unwrap();
    assert_eq!(
        read_local_lyrics(&flac_path, None).unwrap(),
        Some(("[00:10.00]First\n[00:20.00]Second".into(), true))
    );

    let mp3_path = dir.path().join("atomic.mp3");
    std::fs::write(&mp3_path, minimal_mp3_bytes()).unwrap();
    embed_lyrics_in_place(&mp3_path, "Plain MP3 verse").unwrap();
    assert_eq!(
        read_local_lyrics(&mp3_path, None).unwrap(),
        Some(("Plain MP3 verse".into(), false))
    );
}

#[cfg(windows)]
#[test]
fn embed_lyrics_in_place_reports_sharing_violation_when_file_is_open_by_player() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let flac_path = dir.path().join("playing.flac");
    std::fs::write(
        &flac_path,
        include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac"),
    )
    .unwrap();

    // FILE_SHARE_READ (1) without FILE_SHARE_DELETE simulates an active audio playback handle.
    let _playback_handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&flac_path)
        .unwrap();

    let err = embed_lyrics_in_place(&flac_path, "[00:01.00]Hello").unwrap_err();
    assert_eq!(err.code, "file_in_use");
    assert!(err.retryable);
    assert_eq!(
        err.message,
        "Close or pause playback on this track before embedding lyrics."
    );
}

#[test]
fn custom_tags_sanitizes_control_chars_and_enforces_limits() {
    let mut track_obj = serde_json::Map::new();
    let mut options = OutputOptions::default();
    for i in 0..80 {
        let key = format!("field_{i:02}");
        track_obj.insert(key.clone(), json!(format!("val\0_{i}\x07\nok")));
        options.tags.insert(format!("track/{key}"), true);
    }
    track_obj.insert("bad=key".into(), json!("ignored"));
    options.tags.insert("track/bad=key".into(), true);
    track_obj.insert("ctrl_only".into(), json!("\0\x01\x02"));
    options.tags.insert("track/ctrl_only".into(), true);

    let track = ResolvedTrack {
        id: "99".into(),
        title: "Song".into(),
        album_id: "album99".into(),
        disc: 1,
        number: 1,
        unavailable: None,
        track: serde_json::Value::Object(track_obj),
        album: json!({"title": "Album"}).into(),
    };
    let tags = custom_tags(&track, &options);
    assert_eq!(tags.len(), 64);
    assert!(!tags.contains_key("QOBUZ:track/bad=key"));
    assert!(!tags.contains_key("QOBUZ:track/ctrl_only"));
    assert_eq!(tags["QOBUZ:track/field_00"], ["val_0\nok"]);
}

#[test]
fn write_tags_grows_and_shrinks_via_fast_splice_without_corrupting_audio() {
    let dir = tempfile::tempdir().unwrap();
    let flac_path = dir.path().join("splice.flac");
    std::fs::write(
        &flac_path,
        include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac"),
    )
    .unwrap();
    let orig_info = lyrics::read_flac_streaminfo_payload(&flac_path).unwrap();

    let track = ResolvedTrack {
        id: "77".into(),
        title: "Splice Test".into(),
        album_id: "album77".into(),
        disc: 1,
        number: 1,
        unavailable: None,
        track: json!({"title": "Splice Test", "notes": "A".repeat(12_000)}),
        album: json!({"title": "Album"}).into(),
    };
    let mut big_opts = OutputOptions::default();
    big_opts.tags.insert("track/notes".into(), true);
    write_tags(
        &flac_path,
        AudioFormat::Flac,
        &track,
        &big_opts,
        Some(&crate::qobuz::Lyrics {
            text: "Line\n".repeat(500),
            timed: false,
            source: crate::qobuz::LyricsSource::Lrclib,
        }),
        None,
    )
    .unwrap();
    let grown_len = std::fs::metadata(&flac_path).unwrap().len();
    assert!(grown_len > 14_000);
    super::super::codec::verify_sync(&flac_path).unwrap();

    let small_track = ResolvedTrack {
        track: serde_json::json!({"title": "Splice Test", "notes": "short"}),
        ..track
    };
    write_tags(
        &flac_path,
        AudioFormat::Flac,
        &small_track,
        &big_opts,
        Some(&crate::qobuz::Lyrics {
            text: "end".into(),
            timed: false,
            source: crate::qobuz::LyricsSource::Lrclib,
        }),
        None,
    )
    .unwrap();
    let shrunk_len = std::fs::metadata(&flac_path).unwrap().len();
    assert!(shrunk_len < grown_len);
    assert_eq!(
        orig_info,
        lyrics::read_flac_streaminfo_payload(&flac_path).unwrap()
    );
    super::super::codec::verify_sync(&flac_path).unwrap();
}
