use super::*;
use crate::{media::AudioFormat, qobuz::ResolvedTrack};
use image::ImageEncoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;

impl ArtworkCache {
    pub(in crate::media) async fn seed_test_image(
        &self,
        media: &Media,
        directory: &Path,
        bytes: &[u8],
    ) -> PathBuf {
        let file = media.store.stage(directory, ".image").await.unwrap();
        fs::write(file.path(), bytes).unwrap();
        let path = file.path().to_owned();
        assert!(
            self.staged
                .set(Ok(StagedArtwork {
                    file,
                    info: image_data_info(bytes).unwrap(),
                    resolution: ArtworkResolution::Original,
                }))
                .is_ok()
        );
        path
    }

    pub(in crate::media) async fn seed_test_png(&self, media: &Media, directory: &Path) -> PathBuf {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a5u0AAAAASUVORK5CYII="
        ).unwrap();
        self.seed_test_image(media, directory, &bytes).await
    }
}

#[tokio::test]
async fn staged_cover_publishes_once_at_the_final_target_and_preserves_conflicts() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let db = root.join("receipts.sqlite3");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(super::super::RECEIPT_SCHEMA)
        .unwrap();
    let media = Media::new(reqwest::Client::new(), db, root.clone());
    let cancel = CancellationToken::new();
    let recovery = std::sync::Arc::new(crate::recovery::Recovery::default());
    let transfer = recovery.transfer(1, 1, 1, |_| {});
    let track = ResolvedTrack {
        id: "12".into(),
        title: "Song".into(),
        album_id: "001release".into(),
        disc: 2,
        number: 1,
        track: serde_json::json!({}),
        album: serde_json::json!({}).into(),
        unavailable: None,
    };
    let artwork = ArtworkCache::default();
    let staged = artwork.seed_test_png(&media, &root).await;
    let previous_disc = root.join("Disc 2/Album");
    fs::create_dir_all(&previous_disc).unwrap();
    fs::write(previous_disc.join("Front.png"), b"old disc cover").unwrap();
    let provisional = root.join("Provisional/Album [001release]");
    let target = root.join("Delivered/Album [001release]");
    let missing = ArtworkCache::default();
    let error = media
        .prestage_artwork(
            &track,
            &provisional,
            &root,
            ArtworkResolution::Original,
            "Front",
            &transfer,
            &cancel,
            &missing,
            |_| {},
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "artwork_unavailable");
    assert!(!provisional.exists());
    let embed = media
        .artwork_for_embedding(
            &track,
            &provisional,
            &root,
            ArtworkResolution::Original,
            "Front",
            &transfer,
            &cancel,
            &artwork,
            AudioFormat::Flac,
        )
        .await
        .unwrap();
    assert_eq!(embed, staged);
    assert!(!provisional.exists());

    let stopped = CancellationToken::new();
    stopped.cancel();
    let result = media
        .download_artwork(
            &track,
            &target,
            ArtworkResolution::Original,
            "Front",
            &transfer,
            &stopped,
            Some(&artwork),
            |_| {},
        )
        .await;
    assert_eq!(result.err().unwrap().code, "cancelled");
    assert!(!target.exists());
    let saved = media
        .download_artwork(
            &track,
            &target,
            ArtworkResolution::Original,
            "Front",
            &transfer,
            &cancel,
            Some(&artwork),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        saved.path,
        fs::canonicalize(target.join("Front.png")).unwrap()
    );
    assert!(!saved.reused);
    assert_eq!(fs::read(&saved.path).unwrap(), fs::read(&staged).unwrap());
    let verified = ArtworkCache::default();
    media
        .prestage_artwork(
            &track,
            &target,
            &root,
            ArtworkResolution::Original,
            "Front",
            &transfer,
            &cancel,
            &verified,
            |_| {},
        )
        .await
        .unwrap();
    assert!(matches!(verified.staged.get(), Some(Ok(_))));
    media.discard_artwork(verified).await;
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    assert_eq!(
        fs::read(previous_disc.join("Front.png")).unwrap(),
        b"old disc cover"
    );
    assert!(
        media
            .download_artwork(
                &track,
                &target,
                ArtworkResolution::Original,
                "Front",
                &transfer,
                &cancel,
                None,
                |_| {},
            )
            .await
            .unwrap()
            .reused
    );
    fs::write(&saved.path, b"foreign cover").unwrap();
    let retry = recovery.transfer(1, 2, 1, |_| {});
    assert_eq!(
        media
            .download_artwork(
                &track,
                &target,
                ArtworkResolution::Original,
                "Front",
                &retry,
                &cancel,
                Some(&artwork),
                |_| {},
            )
            .await
            .err()
            .unwrap()
            .code,
        "artwork_conflict"
    );
    assert_eq!(fs::read(&saved.path).unwrap(), b"foreign cover");
    let mut track = track;
    track.album = serde_json::json!({
        "title": "Album", "artist": {"name": "Artist"}, "media_count": 2,
    })
    .into();
    for (index, (template, expected)) in [
        ("%album artist%/%album name%", "Artist/Album"),
        (
            "%album artist%/%album name%/Disc %disc number%",
            "Artist/Album",
        ),
        (
            "%album artist%/Disc %disc number%/%album name%",
            "Artist/Album [001release]",
        ),
        ("Disc %disc number%/%album name%", "Album [001release]"),
    ]
    .into_iter()
    .enumerate()
    {
        let output = root.join(format!("Layout {index}"));
        fs::create_dir(&output).unwrap();
        let options = super::super::OutputOptions {
            folder_template: template.into(),
            safe_mode: true,
            embed_cover_art: false,
            ..Default::default()
        };
        let (_, layout) = super::super::plan_output(
            &output,
            &options,
            &track,
            &super::super::DeliveredQuality::requested(2),
            None,
            1,
        )
        .unwrap();
        let directory = layout.cover_dir.as_deref().unwrap();
        assert_eq!(directory, output.join(expected));
        let cover = media
            .download_artwork(
                &track,
                directory,
                options.artwork,
                "Front",
                &retry,
                &cancel,
                Some(&artwork),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            cover.path,
            fs::canonicalize(output.join(expected).join("Front.png")).unwrap()
        );
        for disc in layout.disc_dirs.values() {
            assert!(!disc.join("Front.png").exists());
        }
    }
    media.discard_artwork(artwork).await;
    assert!(!staged.exists());
}

#[test]
fn cover_name_and_planned_booklet_names_follow_windows_rules() {
    for invalid in [
        "../cover",
        "cover.png",
        "NUL",
        "com¹",
        "ends.",
        "has?wildcard",
    ] {
        assert!(validate_cover_filename(invalid).is_err(), "{invalid}");
    }
    for valid in ["", "cover", "front sleeve", "Album.front"] {
        assert!(validate_cover_filename(valid).is_ok(), "{valid}");
    }
    let album = json!({"goodies": [
        {"file_format_id": 21, "title": "Liner Notes", "url": "https://static.qobuz.com/a.pdf"},
        {"file_format_id": 21, "title": "Liner Notes", "url": "https://static.qobuz.com/b.pdf"},
        {"file_format_id": 21, "url": "https://static.qobuz.com/c.pdf"},
        {"file_format_id": 21, "title": "booklet_01", "url": "https://static.qobuz.com/d.pdf"},
        {"file_format_id": 21, "url": "https://static.qobuz.com/e.pdf"}
    ]});
    let names = resolve_booklets(&album, true)
        .into_iter()
        .map(|source| source.name)
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "liner_notes.pdf",
            "liner_notes_02.pdf",
            "booklet_01.pdf",
            "booklet_01_02.pdf",
            "booklet_02.pdf"
        ]
    );
    let unsafe_title = json!({"goodies": [{"file_format_id": 21, "title": "Liner: Notes", "url": "https://static.qobuz.com/notes.pdf"}]});
    assert_eq!(
        resolve_booklets(&unsafe_title, true)[0].name,
        "liner_notes.pdf"
    );
    assert_eq!(
        resolve_booklets(&unsafe_title, false)[0].name,
        "liner__notes.pdf"
    );
    assert!(
        !super::super::metadata::metadata_catalog()
            .iter()
            .find(|field| field.id == "replaygain")
            .unwrap()
            .default_enabled
    );
}

fn sha256_file(path: &Path) -> Vec<u8> {
    Sha256::digest(fs::read(path).unwrap()).to_vec()
}

fn test_track() -> ResolvedTrack {
    ResolvedTrack {
        id: "12".into(),
        title: "Song".into(),
        album_id: "001release".into(),
        disc: 1,
        number: 1,
        track: json!({"title": "Song"}),
        album: json!({"title": "Album", "artist": {"name": "Artist"}}).into(),
        unavailable: None,
    }
}

fn setup_media(root: &Path) -> (Media, crate::recovery::TransferContext, CancellationToken) {
    let db = root.join("receipts.sqlite3");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(super::super::RECEIPT_SCHEMA)
        .unwrap();
    let media = Media::new(reqwest::Client::new(), db, root.to_owned());
    let recovery = std::sync::Arc::new(crate::recovery::Recovery::default());
    let transfer = recovery.transfer(1, 1, 1, |_| {});
    (media, transfer, CancellationToken::new())
}

fn make_noisy_png(width: u32, height: u32, block: u32) -> Vec<u8> {
    let mut rgb = vec![0_u8; (width as usize) * (height as usize) * 3];
    for y in 0..height {
        for x in 0..width {
            let bx = (x / block) as u64;
            let by = (y / block) as u64;
            let mut z =
                (bx.wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ (by.wrapping_mul(0xbf58_476d_1ce4_e5b9));
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 3;
            rgb[idx] = (z & 0xff) as u8;
            rgb[idx + 1] = ((z >> 8) & 0xff) as u8;
            rgb[idx + 2] = ((z >> 16) & 0xff) as u8;
        }
    }
    encode_png_rgb(&rgb, width, height)
}

fn make_oversized_noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut rgb = vec![0_u8; (width as usize) * (height as usize) * 3];
    for y in 0..height {
        for x in 0..width {
            let mut z = (u64::from(x).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ (u64::from(y).wrapping_mul(0xbf58_476d_1ce4_e5b9));
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 3;
            let base_r = ((x * 190) / width) as u8;
            let base_g = ((y * 190) / height) as u8;
            let base_b = (((x + y) * 95) / (width + height)) as u8;
            rgb[idx] = base_r.wrapping_add((z & 0x0f) as u8);
            rgb[idx + 1] = base_g.wrapping_add(((z >> 4) & 0x0f) as u8);
            rgb[idx + 2] = base_b.wrapping_add(((z >> 8) & 0x0f) as u8);
        }
    }
    encode_png_rgb(&rgb, width, height)
}

fn encode_png_rgb(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Default,
        image::codecs::png::FilterType::NoFilter,
    );
    image::ImageEncoder::write_image(encoder, rgb, width, height, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

fn make_padded_jpeg(width: u32, height: u32, target_bytes: usize) -> Vec<u8> {
    let rgb = vec![120_u8; (width as usize) * (height as usize) * 3];
    let config =
        jpegli::encoder::EncoderConfig::new(90.0, jpegli::encoder::ChromaSubsampling::Quarter);
    let mut enc = config
        .encode_from_bytes(width, height, jpegli::encoder::PixelLayout::Rgb8Srgb)
        .unwrap();
    enc.push_packed(&rgb, jpegli::encoder::Unstoppable).unwrap();
    let base = enc.finish().unwrap();
    if base.len() >= target_bytes {
        return base;
    }
    let mut out = Vec::with_capacity(target_bytes + 64);
    out.extend_from_slice(&base[..2]); // SOI
    let mut remaining = target_bytes - base.len();
    while remaining > 0 {
        let payload = remaining.min(65_533);
        let seg_len = (payload + 2) as u16;
        out.extend_from_slice(&[0xff, 0xfe]);
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.resize(out.len() + payload, b'A');
        remaining -= payload;
    }
    out.extend_from_slice(&base[2..]);
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_header_bomb(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&13_u32.to_be_bytes());
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&crc32(b"IEND").to_be_bytes());
    out
}

#[tokio::test]
async fn compliant_covers_pass_through_without_recompression() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let (media, transfer, cancel) = setup_media(&root);
    let track = test_track();

    // 4 MB JPEG
    let jpeg_bytes = make_padded_jpeg(64, 64, 4 * 1024 * 1024);
    assert!(jpeg_bytes.len() >= 4 * 1024 * 1024);
    let jpeg_cache = ArtworkCache::default();
    let jpeg_staged = jpeg_cache.seed_test_image(&media, &root, &jpeg_bytes).await;
    let jpeg_embed = media
        .artwork_for_embedding(
            &track,
            &root.join("missing"),
            &root,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            &jpeg_cache,
            AudioFormat::Flac,
        )
        .await
        .unwrap();
    assert_eq!(jpeg_embed, jpeg_staged);
    assert_eq!(sha256_file(&jpeg_embed), sha256_file(&jpeg_staged));
    assert_eq!(
        jpeg_cache
            .vorbis_encode_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    media.discard_artwork(jpeg_cache).await;

    // 12 MB PNG
    let png_bytes = make_noisy_png(3700, 3700, 2);
    assert!(
        png_bytes.len() > 10 * 1024 * 1024 && png_bytes.len() < 15 * 1024 * 1024,
        "unexpected PNG size: {}",
        png_bytes.len()
    );
    let png_cache = ArtworkCache::default();
    let png_staged = png_cache.seed_test_image(&media, &root, &png_bytes).await;
    let png_embed = media
        .artwork_for_embedding(
            &track,
            &root.join("missing"),
            &root,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            &png_cache,
            AudioFormat::Flac,
        )
        .await
        .unwrap();
    assert_eq!(png_embed, png_staged);
    assert_eq!(sha256_file(&png_embed), sha256_file(&png_staged));
    media.discard_artwork(png_cache).await;
}

#[tokio::test]
async fn oversized_png_compresses_for_vorbis_and_preserves_sidecar() {
    use lofty::{
        config::ParseOptions,
        file::AudioFile,
        ogg::OggPictureStorage,
        picture::{MimeType, PictureInformation},
    };
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let (media, transfer, cancel) = setup_media(&root);
    let track = test_track();

    let png_bytes = make_oversized_noisy_png(4000, 4000);
    assert!(
        png_bytes.len() > vorbis_cover::MAX_VORBIS_PICTURE_BLOCK
            && png_bytes.len() <= super::ART_LIMIT as usize,
        "expected 16..40 MiB PNG, got {} bytes",
        png_bytes.len()
    );
    let cache = ArtworkCache::default();
    cache.seed_test_image(&media, &root, &png_bytes).await;

    let album_dir = root.join("Artist/Album");
    let sidecar = media
        .download_artwork(
            &track,
            &album_dir,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            Some(&cache),
            |_| {},
        )
        .await
        .unwrap();
    let original_sha = Sha256::digest(&png_bytes).to_vec();
    assert_eq!(sha256_file(&sidecar.path), original_sha);

    // MP3 skips Vorbis compression even with oversized cover.
    let mp3_cover = media
        .artwork_for_embedding(
            &track,
            &album_dir,
            &root,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            &cache,
            AudioFormat::Mp3,
        )
        .await
        .unwrap();
    assert_eq!(mp3_cover, sidecar.path);
    assert_eq!(
        cache
            .vorbis_encode_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // FLAC compresses to <16 MiB Jpegli copy even when verified oversized sidecar already exists.
    let embed_path = media
        .artwork_for_embedding(
            &track,
            &album_dir,
            &root,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            &cache,
            AudioFormat::Flac,
        )
        .await
        .unwrap();
    assert_ne!(embed_path, sidecar.path);
    assert!(
        fs::metadata(&embed_path).unwrap().len() <= vorbis_cover::MAX_VORBIS_PICTURE_BLOCK as u64
    );

    let flac_path = album_dir.join("01 - Song.flac");
    let flac_bytes = include_bytes!("../../../tests/fixtures/pipeline-pcm16-mono.flac");
    fs::write(&flac_path, flac_bytes).unwrap();
    let options = super::super::OutputOptions::default();

    // Direct write_tags with oversized PNG is rejected by exact Vorbis block validator.
    let err = super::super::metadata::write_tags(
        &flac_path,
        AudioFormat::Flac,
        &track,
        &options,
        None,
        Some(&sidecar.path),
    )
    .unwrap_err();
    assert_eq!(err.code, "artwork_embed");

    // write_tags with compressed Jpegli copy succeeds and preserves PCM MD5.
    super::super::metadata::write_tags(
        &flac_path,
        AudioFormat::Flac,
        &track,
        &options,
        None,
        Some(&embed_path),
    )
    .unwrap();
    super::super::codec::verify(&flac_path, &cancel)
        .await
        .unwrap();
    let mut file = fs::File::open(&flac_path).unwrap();
    let flac = lofty::flac::FlacFile::read_from(&mut file, ParseOptions::new()).unwrap();
    assert_eq!(flac.pictures().len(), 1);
    let (pic, info) = &flac.pictures()[0];
    assert_eq!(pic.mime_type(), Some(&MimeType::Jpeg));
    assert_eq!((info.width, info.height), (4000, 4000));
    let serialized = pic.as_flac_bytes(PictureInformation::default(), false);
    assert!(serialized.len() <= vorbis_cover::MAX_VORBIS_PICTURE_BLOCK);
    assert_eq!(sha256_file(&sidecar.path), original_sha);

    // A fresh ArtworkCache on disk with existing >16 MiB sidecar also compresses cleanly.
    let fresh_cache = ArtworkCache::default();
    let fresh_embed = media
        .artwork_for_embedding(
            &track,
            &album_dir,
            &root,
            ArtworkResolution::Original,
            "cover",
            &transfer,
            &cancel,
            &fresh_cache,
            AudioFormat::Flac,
        )
        .await
        .unwrap();
    assert_ne!(fresh_embed, sidecar.path);
    media.discard_artwork(fresh_cache).await;
    media.discard_artwork(cache).await;
    assert!(!embed_path.exists());
}

#[tokio::test]
async fn artwork_cache_encodes_oversized_cover_once_across_five_tracks() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let (media, transfer, cancel) = setup_media(&root);
    let track = test_track();

    let png_bytes = make_oversized_noisy_png(4000, 4000);
    assert!(
        png_bytes.len() > vorbis_cover::MAX_VORBIS_PICTURE_BLOCK
            && png_bytes.len() <= super::ART_LIMIT as usize,
        "expected 16..40 MiB PNG, got {} bytes",
        png_bytes.len()
    );
    let cache = ArtworkCache::default();
    cache.seed_test_image(&media, &root, &png_bytes).await;

    let mut paths = Vec::new();
    for _ in 0..5 {
        let embed = media
            .artwork_for_embedding(
                &track,
                &root.join("missing"),
                &root,
                ArtworkResolution::Original,
                "cover",
                &transfer,
                &cancel,
                &cache,
                AudioFormat::Flac,
            )
            .await
            .unwrap();
        paths.push(embed);
    }
    assert!(paths.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(
        cache
            .vorbis_encode_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    media.discard_artwork(cache).await;
    assert!(!paths[0].exists());
}

#[tokio::test]
async fn decompression_bomb_is_rejected_and_cancelled_token_aborts() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let (media, _, cancel) = setup_media(&root);

    let bomb_path = root.join("bomb.png");
    fs::write(&bomb_path, png_header_bomb(20_000, 20_000)).unwrap();
    let err = vorbis_cover::compress_for_vorbis_embed(&media, &bomb_path, &root, &cancel)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, "artwork_embed");

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let err = vorbis_cover::compress_for_vorbis_embed(&media, &bomb_path, &root, &cancelled)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, "cancelled");
}

#[test]
fn validate_rejects_truncated_and_corrupted_headers_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let samples: &[&[u8]] = &[
        b"",
        b"\xff\xd8\xff\xd9",
        b"\xff\xd8\xff\xff\xff\xd9",
        b"\xff\xd8\xff\xc0\x00\x05\x08\x00\x01\xff\xd9",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x00\x00\x00\x00\x01\x08\x02\x00\x00\x00IEND\x00\x00\x00\x00",
        b"GIF89a\x00\x00\x01\x00\x00\x00\x00;",
        b"GIF89a\x01\x00\x01\x00\x00",
        b"GIF89a\x00\x00",
        b"RIFF\x10\x00\x00\x00WEBPVP8L",
        b"RIFF\x11\x00\x00\x00WEBPVP8L\x00\x00\x00\x00\x2f",
        b"RIFF\x12\x00\x00\x00WEBPVP8X\x00\x00\x00\x00\x00\x00",
    ];
    for (idx, &sample) in samples.iter().enumerate() {
        assert!(image_data_info(sample).is_err(), "sample {idx}");
        let path = dir.path().join(format!("bad_{idx}.bin"));
        fs::write(&path, sample).unwrap();
        assert!(validate::image_info(&path).is_err(), "file {idx}");
    }
}

#[tokio::test]
async fn vorbis_cover_applies_exif_orientation_and_display_p3_icc_conversion() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let (media, _, cancel) = setup_media(&root);

    // Build an oversized (>16.7 MiB) non-square 3600x3200 PNG with Display-P3 ICC + EXIF 6 (Rotate90).
    let (w, h) = (3600_u32, 3200_u32);
    let mut rgb = vec![0_u8; (w as usize) * (h as usize) * 3];
    for y in 0..h {
        for x in 0..w {
            let mut z = (u64::from(x).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ (u64::from(y).wrapping_mul(0xbf58_476d_1ce4_e5b9));
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            let idx = ((y as usize) * (w as usize) + (x as usize)) * 3;
            let (base_r, base_g, base_b) = if x < w / 2 {
                (230_u8, 25_u8, 25_u8)
            } else {
                (25_u8, 200_u8, 40_u8)
            };
            rgb[idx] = base_r.wrapping_add((z & 0x0f) as u8);
            rgb[idx + 1] = base_g.wrapping_add(((z >> 4) & 0x0f) as u8);
            rgb[idx + 2] = base_b.wrapping_add(((z >> 8) & 0x0f) as u8);
        }
    }
    let p3 = moxcms::ColorProfile::new_display_p3();
    let mut png_bytes = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut png_bytes,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    );
    encoder.set_icc_profile(p3.encode().unwrap()).unwrap();
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap();
    image::ImageEncoder::write_image(encoder, &rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
    assert!(
        png_bytes.len() > vorbis_cover::MAX_VORBIS_PICTURE_BLOCK,
        "expected oversized PNG > 16 MiB, got {}",
        png_bytes.len()
    );

    let src_path = root.join("oriented_p3.png");
    fs::write(&src_path, &png_bytes).unwrap();
    let stage = vorbis_cover::compress_for_vorbis_embed(&media, &src_path, &root, &cancel)
        .await
        .unwrap();
    let out_bytes = fs::read(stage.path()).unwrap();
    assert!(
        vorbis_cover::vorbis_picture_block_len("image/jpeg", "", out_bytes.len())
            <= vorbis_cover::MAX_VORBIS_PICTURE_BLOCK
    );

    let decoded = image::load_from_memory(&out_bytes).unwrap().into_rgb8();
    // EXIF 6 rotates 3600x3200 -> 3200x3600 (or proportionally scaled keeping height > width).
    assert!(
        decoded.height() > decoded.width(),
        "expected rotated aspect ratio"
    );
    assert_eq!(decoded.dimensions(), (h, w));

    // Top-left quadrant originally had x < w/2 (red); after Rotate90 CW it sits in top rows.
    let top_px = decoded.get_pixel(decoded.width() / 2, 100).0;
    let bot_px = decoded
        .get_pixel(decoded.width() / 2, decoded.height() - 100)
        .0;
    assert!(
        top_px[0] > 180 && top_px[1] < 90,
        "top should be red-dominant: {top_px:?}"
    );
    assert!(
        bot_px[1] > 160 && bot_px[0] < 90,
        "bottom should be green-dominant: {bot_px:?}"
    );
    media.store.discard(stage).await;
}
