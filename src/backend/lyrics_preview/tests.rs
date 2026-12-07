use super::*;
use crate::media::metadata::embed_lyrics_in_place;

#[test]
fn reads_sidecar_and_embedded_lyrics_into_structured_preview() {
    let dir = tempfile::tempdir().unwrap();
    let flac_path = dir.path().join("track.flac");
    std::fs::write(
        &flac_path,
        include_bytes!("../../tests/fixtures/pipeline-pcm16-mono.flac"),
    )
    .unwrap();
    embed_lyrics_in_place(&flac_path, "[00:02.00]Embedded line").unwrap();

    let embedded_preview = read_local_preview(TrackLyricsSource {
        track_id: "42".into(),
        title: "Track Title".into(),
        artist: "Artist".into(),
        audio_path: flac_path.clone(),
        sidecar_path: None,
    })
    .unwrap();
    assert_eq!(embedded_preview.track_id, "42");
    assert!(embedded_preview.timed);
    assert_eq!(
        embedded_preview.lines,
        vec![LyricsLine {
            start_ms: Some(2_000),
            text: "Embedded line".into(),
        }]
    );

    let sidecar_path = dir.path().join("track.lrc");
    std::fs::write(&sidecar_path, "[00:05.50]Sidecar line").unwrap();
    let sidecar_preview = read_local_preview(TrackLyricsSource {
        track_id: "42".into(),
        title: "Track Title".into(),
        artist: "Artist".into(),
        audio_path: flac_path,
        sidecar_path: Some(sidecar_path),
    })
    .unwrap();
    assert!(sidecar_preview.timed);
    assert_eq!(
        sidecar_preview.lines,
        vec![LyricsLine {
            start_ms: Some(5_500),
            text: "Sidecar line".into(),
        }]
    );
}

#[test]
fn cache_bounds_entries_and_supports_file_eviction_and_clear() {
    let cache = LyricsPreviewCache::default();
    for id in 0..70_u64 {
        cache.insert(
            1,
            id,
            LyricsPreviewDto {
                track_id: id.to_string(),
                title: format!("Title {id}"),
                artist: "Artist".into(),
                timed: false,
                lines: Vec::new(),
            },
        );
    }
    assert!(cache.get(1, 0).is_none());
    assert!(cache.get(1, 69).is_some());

    cache.evict_file(1, 69);
    assert!(cache.get(1, 69).is_none());
    assert!(cache.get(1, 68).is_some());

    cache.clear();
    assert!(cache.get(1, 68).is_none());
}
