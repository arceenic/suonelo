//! Deterministic performance benchmark entrypoints (`#[ignore]`, invoked by `scripts/benchmarks/`).

use crate::{
    app::App,
    explore::{self, ExploreFeedRequest},
    locations::BootstrapConfig,
    media::{
        Media,
        explore_artwork::{Ladder, SourceClass, TransformWorker},
    },
    qobuz::{AccessMode, Credentials, QobuzClient, TokenTransport, explore::ExploreCategory},
    recovery::RetryBudget,
    search,
    vault::Vault,
};
use decibri_decode::{AudioSpec, FlacWriter};
use image::{DynamicImage, ImageEncoder, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use serde_json::json;
use std::{
    fs,
    io::Cursor,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
fn working_set_bytes() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem: *mut Counters,
            cb: u32,
        ) -> i32;
    }
    let mut info = Counters {
        cb: std::mem::size_of::<Counters>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; `info` is stack-allocated with exact `cb`.
    let proc = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
    // SAFETY: `ppsmem` points to valid writable `Counters` matching `info.cb`.
    let ok = unsafe { K32GetProcessMemoryInfo(proc.0, &mut info, info.cb) };
    assert_ne!(ok, 0);
    info.working_set_size as u64
}

#[cfg(unix)]
fn working_set_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `usage` is valid uninitialized storage passed to `getrusage`.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: `getrusage` succeeded and initialized `usage`.
    let maxrss = unsafe { usage.assume_init().ru_maxrss } as u64;
    if cfg!(target_os = "macos") {
        maxrss
    } else {
        maxrss * 1024
    }
}

fn emit_bench_json(value: serde_json::Value) {
    println!(
        "BENCH_JSON:{}",
        serde_json::to_string(&value).expect("serialize bench json")
    );
}

#[tokio::test]
#[ignore = "run through scripts/benchmarks/bench-launch.ps1"]
async fn launch_cold_and_warm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let local_root = dir.path().join("profile");
    let data_dir = local_root.join("data");
    fs::create_dir_all(&data_dir).expect("create data dir");
    BootstrapConfig::save(&local_root, &BootstrapConfig::app_data()).expect("save bootstrap");

    let mut db_bytes = 0u64;
    if let Some(src_db) = std::env::var_os("SUONELO_BENCH_DB").map(PathBuf::from)
        && src_db.is_file()
    {
        let dst_db = data_dir.join("suonelo.sqlite3");
        fs::copy(&src_db, &dst_db).expect("copy isolated db");
        db_bytes = fs::metadata(&dst_db).map(|m| m.len()).unwrap_or(0);
    }

    if let Some(src_vault) = std::env::var_os("SUONELO_BENCH_VAULT").map(PathBuf::from)
        && src_vault.is_file()
    {
        fs::copy(&src_vault, data_dir.join("credentials.vault")).expect("copy vault read-only");
    }

    #[cfg(windows)]
    let webview_ok = crate::platform::windows::check_webview_runtime();
    #[cfg(not(windows))]
    let webview_ok = true;
    let cold_start = Instant::now();
    let (vault_decrypted, bookmark_count) = {
        let app = App::initialize_from_local_root(local_root.clone(), None).expect("cold init");
        let dto = app.bootstrap_dto();
        let vault_decrypted = dto.account.has_saved_credentials || dto.account.has_token;
        let bookmark_count = dto.bookmarks.len();
        app.shutdown().await;
        drop(app);
        (vault_decrypted, bookmark_count)
    };
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1_000.0;

    let mut warm_runs = Vec::with_capacity(5);
    for _ in 0..5 {
        let warm_start = Instant::now();
        #[cfg(windows)]
        let _ = crate::platform::windows::check_webview_runtime();
        {
            let app = App::initialize_from_local_root(local_root.clone(), None).expect("warm init");
            let _dto = app.bootstrap_dto();
            app.shutdown().await;
            drop(app);
        }
        let elapsed = warm_start.elapsed().as_secs_f64() * 1_000.0;
        warm_runs.push(elapsed);
    }
    warm_runs.sort_by(f64::total_cmp);
    let warm_ms = warm_runs[warm_runs.len() / 2];

    emit_bench_json(json!({
        "cold_ms": cold_ms,
        "warm_ms": warm_ms,
        "warm_runs_ms": warm_runs,
        "db_bytes": db_bytes,
        "vault_decrypted": vault_decrypted,
        "bookmark_count": bookmark_count,
        "webview_ok": webview_ok,
    }));
}

#[tokio::test]
#[ignore = "run through scripts/benchmarks/bench-launch.ps1"]
async fn prepare_synthetic_launch_profile() {
    let prep_root = std::env::var_os("SUONELO_BENCH_PREP_DIR")
        .map(PathBuf::from)
        .expect("SUONELO_BENCH_PREP_DIR is required");
    let data_dir = prep_root.join("data");
    fs::create_dir_all(&data_dir).expect("create synthetic data dir");
    BootstrapConfig::save(&prep_root, &BootstrapConfig::app_data()).expect("save bootstrap");

    {
        let app = App::initialize_from_local_root(prep_root.clone(), None).expect("prep app init");
        app.shutdown().await;
        drop(app);
    }

    let db_path = data_dir.join("suonelo.sqlite3");
    {
        let mut conn = rusqlite::Connection::open(&db_path).expect("open synthetic sqlite");
        let payload = format!("data:image/jpeg;base64,{}", "Q".repeat(131_072));
        let byte_len = payload.len() as i64;
        let tx = conn.transaction().expect("begin tx");
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO explore_artwork_cache
                     (url_hash, data_uri, byte_len, fetched_at)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .expect("prepare insert");
            for i in 0..200_i64 {
                let hash = format!("bench_artwork_{i:04}");
                stmt.execute(rusqlite::params![
                    hash,
                    payload,
                    byte_len,
                    1_765_000_000_i64 + i
                ])
                .expect("insert artwork row");
            }
        }
        tx.commit().expect("commit synthetic rows");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint synthetic db");
    }
    for ext in ["suonelo.sqlite3-wal", "suonelo.sqlite3-shm"] {
        let sidecar = data_dir.join(ext);
        if sidecar.exists() {
            let _ = fs::remove_file(sidecar);
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let vault_path_str = {
        let vault_path = data_dir.join("credentials.vault");
        let mut vault = Vault::new(vault_path.clone());
        let creds = Credentials {
            token: "bench_tok_0123456789abcdef0123456789abcdef".into(),
            app_id: "123456789".into(),
            app_secret: "bench_app_secret_0123456789abcdef".into(),
            transport: TokenTransport::HeaderOnly,
            access_mode: AccessMode::Full,
        };
        vault
            .save(creds, "bench-user-1".to_owned())
            .expect("save synthetic dpapi vault");
        Some(vault_path.to_string_lossy().into_owned())
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let vault_path_str: Option<String> = None;

    let db_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    emit_bench_json(json!({
        "db_path": db_path.to_string_lossy(),
        "vault_path": vault_path_str,
        "db_bytes": db_bytes,
    }));
}

fn correlated_24_192_samples(seconds: usize) -> Vec<f32> {
    let frames = 192_000 * seconds;
    let scale = (1u32 << 23) as f32;
    let mut samples = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let t = f as f64;
        let l = ((t * 0.017).sin() * 4_500_000.0 + (t * 0.053).cos() * 1_200_000.0) as i32;
        let r = l + ((t * 0.023).sin() * 350_000.0) as i32;
        samples.push(l as f32 / scale);
        samples.push(r as f32 / scale);
    }
    samples
}

#[tokio::test]
#[ignore = "run through scripts/benchmarks/bench-flac.ps1"]
async fn flac_encode_throughput() {
    let dir = tempfile::tempdir().expect("tempdir");
    let audio_secs = 20usize;
    let pcm_bytes = 192_000_u64 * audio_secs as u64 * 2 * 3;
    let input = if let Some(path) = std::env::var_os("SUONELO_BENCH_FLAC_INPUT").map(PathBuf::from)
        && path.is_file()
    {
        path
    } else {
        let generated = dir.path().join("input_20s.flac");
        let samples = correlated_24_192_samples(audio_secs);
        let raw = FlacWriter::new(AudioSpec::new(192_000, 2), 24)
            .with_level(0)
            .to_bytes(&samples)
            .expect("generate level-0 flac");
        fs::write(&generated, &raw).expect("write generated flac");
        generated
    };

    let xiph_out = dir.path().join("xiph_20s.flac");
    let xiph_bytes = std::env::var("SUONELO_BENCH_FLAC_XIPH_BYTES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .or_else(|| {
            let status = std::process::Command::new("flac")
                .args([
                    "-s",
                    "-8",
                    "--threads=1",
                    "--no-padding",
                    "--no-seektable",
                    "-f",
                    "-o",
                ])
                .arg(&xiph_out)
                .arg(&input)
                .status()
                .ok()?;
            status
                .success()
                .then(|| fs::metadata(&xiph_out).ok().map(|m| m.len()))
                .flatten()
        })
        .unwrap_or(1);

    let cancel = CancellationToken::new();
    let encoded_single = dir.path().join("native_single.flac");
    let t0 = Instant::now();
    Media::bench_codec_encode(&input, &encoded_single, &cancel)
        .await
        .expect("single encode");
    let single_encode_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    let encoded_bytes = fs::metadata(&encoded_single).expect("stat encoded").len();

    let t_ver = Instant::now();
    Media::bench_codec_verify(&encoded_single, &cancel)
        .await
        .expect("verify encoded");
    let verify_ms = t_ver.elapsed().as_secs_f64() * 1_000.0;

    let baseline_ws = working_set_bytes();
    let peak = Arc::new(AtomicU64::new(baseline_ws));
    let done = Arc::new(AtomicBool::new(false));
    let peak_ref = peak.clone();
    let done_ref = done.clone();
    let monitor = std::thread::spawn(move || {
        while !done_ref.load(Ordering::Relaxed) {
            peak_ref.fetch_max(working_set_bytes(), Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    let t_conc = Instant::now();
    let mut set = tokio::task::JoinSet::new();
    for job in 0..3 {
        let src = input.clone();
        let dst = dir.path().join(format!("conc_{job}.flac"));
        set.spawn(
            async move { Media::bench_codec_encode(&src, &dst, &CancellationToken::new()).await },
        );
    }
    while let Some(res) = set.join_next().await {
        res.expect("join").expect("concurrent encode");
    }
    let concurrent3_encode_ms = t_conc.elapsed().as_secs_f64() * 1_000.0;
    done.store(true, Ordering::Relaxed);
    monitor.join().expect("monitor join");
    let peak_delta_mib =
        peak.load(Ordering::Relaxed).saturating_sub(baseline_ws) as f64 / (1024.0 * 1024.0);

    let pcm_mib = pcm_bytes as f64 / (1024.0 * 1024.0);
    let single_mb_per_sec = pcm_mib / (single_encode_ms / 1_000.0);
    let concurrent3_mb_per_sec = (pcm_mib * 3.0) / (concurrent3_encode_ms / 1_000.0);
    let single_realtime_x = (audio_secs as f64 * 1_000.0) / single_encode_ms;
    let ratio = encoded_bytes as f64 / (xiph_bytes.max(1) as f64);

    if let Some(save_out) = std::env::var_os("SUONELO_BENCH_FLAC_OUT").filter(|v| !v.is_empty()) {
        fs::copy(&encoded_single, save_out).expect("export encoded flac for xiph -t");
    }

    emit_bench_json(json!({
        "audio_secs": audio_secs,
        "pcm_bytes": pcm_bytes,
        "single_encode_ms": single_encode_ms,
        "single_mb_per_sec": single_mb_per_sec,
        "single_realtime_x": single_realtime_x,
        "concurrent3_encode_ms": concurrent3_encode_ms,
        "concurrent3_mb_per_sec": concurrent3_mb_per_sec,
        "verify_ms": verify_ms,
        "encoded_bytes": encoded_bytes,
        "xiph_bytes": xiph_bytes,
        "ratio": ratio,
        "peak_delta_mib": peak_delta_mib,
    }));
}

fn build_jpeg(width: u32, height: u32, seed: u32, p3_icc: Option<&[u8]>) -> Vec<u8> {
    let img = RgbImage::from_fn(width, height, |x, y| {
        let v = x
            .wrapping_mul(17)
            .wrapping_add(y.wrapping_mul(31))
            .wrapping_add(seed);
        Rgb([
            ((x / 3 + v / 64) % 256) as u8,
            ((y / 3 + (x ^ y) / 16) % 256) as u8,
            (((x + y) / 5 + seed) % 256) as u8,
        ])
    });
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
    if let Some(icc) = p3_icc {
        let _ = encoder.set_icc_profile(icc.to_vec());
    }
    encoder
        .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .expect("encode synthetic jpeg");
    out
}

fn build_hires_rgba16_oriented_p3(p3_icc: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(4096 * 4096 * 8);
    for y in 0..4096_u32 {
        for x in 0..4096_u32 {
            for ch in [
                ((x / 16) % 256) * 257,
                ((y / 16) % 256) * 257,
                (((x + y) / 32) % 256) * 257,
                ((x / 32) % 256) * 257,
            ] {
                raw.extend_from_slice(&(ch as u16).to_ne_bytes());
            }
        }
    }
    let mut out = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder.set_icc_profile(p3_icc.to_vec()).expect("set icc");
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .expect("set exif");
    encoder
        .write_image(&raw, 4096, 4096, image::ExtendedColorType::Rgba16)
        .expect("encode rgba16 png");
    out
}

fn build_oversized_vorbis_png() -> Vec<u8> {
    // High-entropy RGBA8 3200x3200 PNG > 16.7 MiB to exercise vorbis_cover compression + downscaling.
    let img = RgbaImage::from_fn(3200, 3200, |x, y| {
        let mut h = u64::from(x).wrapping_mul(0x9E37_79B1_85EB_CA87)
            ^ u64::from(y).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        h ^= h >> 29;
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        Rgba([
            ((h & 0xFF) ^ u64::from(x & 0x7F)) as u8,
            (((h >> 8) & 0xFF) ^ u64::from(y & 0x7F)) as u8,
            (((h >> 16) & 0xFF) ^ u64::from((x + y) & 0x7F)) as u8,
            220,
        ])
    });
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode oversized png");
    let bytes = out.into_inner();
    assert!(
        bytes.len() > 16_773_120,
        "oversized png len={} must exceed embed budget",
        bytes.len()
    );
    bytes
}

#[tokio::test]
#[ignore = "run through scripts/benchmarks/bench-image.ps1"]
async fn image_compression_throughput() {
    let p3_icc = moxcms::ColorProfile::new_display_p3()
        .encode()
        .expect("p3 icc");
    let fixtures: Vec<(SourceClass, Vec<u8>)> = vec![
        (SourceClass::Standard, build_jpeg(1200, 1200, 11, None)),
        (
            SourceClass::Standard,
            build_jpeg(1200, 1200, 29, Some(&p3_icc)),
        ),
        (SourceClass::Standard, build_jpeg(1200, 1200, 47, None)),
        (
            SourceClass::Standard,
            build_jpeg(1200, 1200, 73, Some(&p3_icc)),
        ),
        (
            SourceClass::Hires,
            build_jpeg(4096, 4096, 101, Some(&p3_icc)),
        ),
        (SourceClass::Hires, build_hires_rgba16_oriented_p3(&p3_icc)),
    ];
    let vorbis_png = build_oversized_vorbis_png();
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("data")).expect("create data dir");
    let vorbis_path = dir.path().join("oversized.png");
    fs::write(&vorbis_path, &vorbis_png).expect("write vorbis source");
    let app = App::initialize_root(dir.path().to_path_buf()).expect("init app");

    let mut worker = TransformWorker::default();
    let cancel = CancellationToken::new();
    let mut decode_ms = 0.0;
    let mut profile_flatten_ms = 0.0;
    let mut orient_ms = 0.0;
    let mut resize_ms = 0.0;
    let mut encode_ms = 0.0;
    let mut total_jpeg_bytes = 0usize;
    let mut sets_count = 0usize;

    let explore_start = Instant::now();
    for (class, bytes) in &fixtures {
        for ladder in [Ladder::Album, Ladder::Playlist] {
            let set = worker
                .transform(bytes, *class, ladder, &cancel)
                .expect("explore artwork transform");
            decode_ms += set.timings.decode_ms;
            profile_flatten_ms += set.timings.profile_flatten_ms;
            orient_ms += set.timings.orient_ms;
            resize_ms += set.timings.resize_ms;
            encode_ms += set.timings.encode_ms;
            total_jpeg_bytes += set.variants.iter().map(|v| v.jpeg.len()).sum::<usize>();
            sets_count += 1;
        }
    }
    let explore_total_ms = explore_start.elapsed().as_secs_f64() * 1_000.0;

    let vorbis_start = Instant::now();
    let vorbis_bytes = app
        .media
        .bench_vorbis_cover(&vorbis_path, dir.path())
        .await
        .expect("vorbis compress");
    let vorbis_ms = vorbis_start.elapsed().as_secs_f64() * 1_000.0;
    app.shutdown().await;
    drop(app);

    let total_ms = explore_total_ms + vorbis_ms;
    // 4 * 2 * 1.44 MP + 2 * 2 * 16.777216 MP + 10.24 MP (vorbis)
    let input_megapixels = 4.0 * 2.0 * 1.44 + 2.0 * 2.0 * 16.777_216 + 10.24;
    let megapixels_per_sec = input_megapixels / (total_ms / 1_000.0);
    let sets_per_sec = sets_count as f64 / (explore_total_ms / 1_000.0);

    emit_bench_json(json!({
        "sets": sets_count,
        "input_megapixels": input_megapixels,
        "explore_total_ms": explore_total_ms,
        "vorbis_ms": vorbis_ms,
        "total_ms": total_ms,
        "megapixels_per_sec": megapixels_per_sec,
        "sets_per_sec": sets_per_sec,
        "decode_ms": decode_ms,
        "profile_flatten_ms": profile_flatten_ms,
        "orient_ms": orient_ms,
        "resize_ms": resize_ms,
        "encode_ms": encode_ms,
        "total_jpeg_bytes": total_jpeg_bytes,
        "vorbis_bytes": vorbis_bytes,
        "cpu_extensions": worker.cpu_extensions(),
    }));
}

fn check_live_vault() -> Option<Credentials> {
    let dir = tempfile::tempdir().ok()?;
    let src = std::env::var_os("SUONELO_BENCH_VAULT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|base| PathBuf::from(base).join("suonelo/data/credentials.vault"))
        })?;
    if !src.is_file() {
        return None;
    }
    let dst = dir.path().join("credentials.vault");
    fs::copy(src, &dst).ok()?;
    let vault = Vault::new(dst);
    vault.credentials().cloned()
}

fn mock_explore_albums_json() -> String {
    let items: Vec<serde_json::Value> = (0..24)
        .map(|i| {
            json!({
                "id": format!("alb_{i:04}"),
                "title": format!("Midnight Harmonies Vol. {i}..."),
                "version": "Remastered Deluxe",
                "displayable": true,
                "streamable": true,
                "hires": true,
                "parental_warning": i % 4 == 0,
                "tracks_count": 12,
                "duration": 2840,
                "maximum_bit_depth": 24,
                "maximum_sampling_rate": 96.0,
                "release_date_original": "2024-06-15",
                "artist": { "id": 1000 + i, "name": format!("Artist {i} Trio") },
                "genre": { "id": 80, "name": "Jazz" },
                "awards": [{ "name": "Qobuzissime" }],
                "description": "<p>Recorded live in <b>Paris</b> &amp; mastered for studio clarity...<script>ignore()</script></p>",
                "image": { "large": format!("https://static.qobuz.com/images/covers/{i}_600.jpg?token=secret&size=600") },
                "user_auth_token": "strip-me",
                "copyright": "2024 Example Studio Label"
            })
        })
        .collect();
    serde_json::to_string(&json!({ "albums": { "total": 240, "items": items } })).expect("json")
}

fn mock_explore_playlists_json() -> String {
    let items: Vec<serde_json::Value> = (0..24)
        .map(|i| {
            json!({
                "id": 90_000 + i,
                "name": format!("Editorial Session {i}..."),
                "owner": { "name": "Qobuz Editorial" },
                "genres": [{ "id": 80, "name": "Jazz" }],
                "tracks_count": 30,
                "duration": 6400,
                "description": "<div>Late night <i>acoustic</i> sets &amp; rarities.</div>",
                "image_rectangle": [format!("https://static.qobuz.com/img/pl_{i}.jpg?user_auth_token=leak")]
            })
        })
        .collect();
    serde_json::to_string(&json!({ "playlists": { "total": 120, "items": items } })).expect("json")
}

fn mock_album_detail_json() -> String {
    let tracks: Vec<serde_json::Value> = (1..=20)
        .map(|n| {
            json!({
                "id": 500_000 + n,
                "title": format!("Track Movement {n}..."),
                "version": "2024 Remaster",
                "track_number": n,
                "media_number": 1,
                "duration": 240,
                "maximum_bit_depth": 24,
                "maximum_sampling_rate": 192.0,
                "hires": true,
                "streamable": true,
                "displayable": true,
                "performer": { "id": 1000, "name": "Artist 0 Trio" },
                "artists": [{ "id": 1000, "name": "Artist 0 Trio", "roles": ["main-artist"] }],
                "genre": { "id": 80, "name": "Jazz" },
                "copyright": "Studio Notice"
            })
        })
        .collect();
    serde_json::to_string(&json!({
        "id": "salb_000",
        "title": "Midnight Harmonies Vol. 0",
        "version": "Remastered Deluxe",
        "artist": { "id": 1000, "name": "Artist 0 Trio" },
        "genre": { "id": 80, "name": "Jazz" },
        "tracks_count": 20,
        "duration": 4800,
        "maximum_bit_depth": 24,
        "maximum_sampling_rate": 192.0,
        "hires": true,
        "streamable": true,
        "displayable": true,
        "release_date_original": "2024-06-15",
        "image": { "large": "https://static.qobuz.com/images/covers/0_600.jpg" },
        "tracks": { "total": 20, "offset": 0, "items": tracks }
    }))
    .expect("json")
}

fn mock_catalog_search_json() -> String {
    let albums: Vec<serde_json::Value> = (0..20)
        .map(|i| {
            json!({
                "id": format!("salb_{i:03}"),
                "title": format!("Blue Horizon {i}..."),
                "version": "Deluxe",
                "displayable": true,
                "streamable": true,
                "hires": true,
                "tracks_count": 10,
                "duration": 2200,
                "maximum_bit_depth": 24,
                "maximum_sampling_rate": 96.0,
                "release_date_original": "2023-05-01",
                "artist": { "id": 2000 + i, "name": format!("Horizon Ensemble {i}") },
                "artists": [{ "id": 2000 + i, "name": format!("Horizon Ensemble {i}"), "roles": ["main-artist"] }],
                "genre": { "id": 80, "name": "Jazz" },
                "image": { "large": format!("https://static.qobuz.com/covers/s_{i}.jpg") }
            })
        })
        .collect();
    let tracks: Vec<serde_json::Value> = (0..20)
        .map(|i| {
            json!({
                "id": 800_000 + i,
                "title": format!("Blue Step {i}..."),
                "displayable": true,
                "streamable": true,
                "hires": true,
                "duration": 210,
                "track_number": i + 1,
                "media_number": 1,
                "maximum_bit_depth": 24,
                "maximum_sampling_rate": 96.0,
                "performer": { "id": 2000 + i, "name": format!("Horizon Ensemble {i}") },
                "artists": [{ "id": 2000 + i, "name": format!("Horizon Ensemble {i}"), "roles": ["main-artist"] }],
                "album": albums[i % albums.len()].clone()
            })
        })
        .collect();
    let artists: Vec<serde_json::Value> = (0..20)
        .map(|i| json!({ "id": 2000 + i, "name": format!("Horizon Ensemble {i}"), "albums_count": 8 }))
        .collect();
    serde_json::to_string(&json!({
        "albums": { "total": 20, "offset": 0, "items": albums },
        "tracks": { "total": 20, "offset": 0, "items": tracks },
        "artists": { "total": 20, "offset": 0, "items": artists }
    }))
    .expect("json")
}

fn mock_stream_offer_json() -> String {
    serde_json::to_string(&json!({
        "url": "https://streaming.qobuz.com/file?track=500001",
        "format_id": 27,
        "bit_depth": 24,
        "sampling_rate": 192.0,
        "sample": false,
        "restrictions": []
    }))
    .expect("json")
}

async fn spawn_loopback_qobuz() -> (std::net::SocketAddr, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let stop = CancellationToken::new();
    let stop_accept = stop.clone();

    let albums = Arc::new(mock_explore_albums_json());
    let playlists = Arc::new(mock_explore_playlists_json());
    let detail = Arc::new(mock_album_detail_json());
    let search = Arc::new(mock_catalog_search_json());
    let stream = Arc::new(mock_stream_offer_json());

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_accept.cancelled() => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { break };
                    let (albums, playlists, detail, search, stream) = (
                        albums.clone(), playlists.clone(), detail.clone(), search.clone(), stream.clone()
                    );
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let mut filled = 0usize;
                        loop {
                            while !buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                                if filled == buf.len() {
                                    buf.resize(buf.len() * 2, 0);
                                }
                                let Ok(n) = sock.read(&mut buf[filled..]).await else { return };
                                if n == 0 { return; }
                                filled += n;
                            }
                            let header_end = buf[..filled]
                                .windows(4)
                                .position(|w| w == b"\r\n\r\n")
                                .expect("header end") + 4;
                            let req = String::from_utf8_lossy(&buf[..header_end]);
                            let first_line = req.lines().next().unwrap_or("");
                            let body: &str = if first_line.contains("playlist/getFeatured") {
                                &playlists
                            } else if first_line.contains("album/getFeatured") {
                                &albums
                            } else if first_line.contains("album/get") {
                                &detail
                            } else if first_line.contains("catalog/search")
                                || first_line.contains("album/search")
                                || first_line.contains("track/search")
                                || first_line.contains("artist/search")
                            {
                                &search
                            } else if first_line.contains("track/getFileUrl") {
                                &stream
                            } else {
                                "{}"
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                body.len()
                            );
                            if sock.write_all(resp.as_bytes()).await.is_err() { return; }
                            if sock.write_all(body.as_bytes()).await.is_err() { return; }
                            buf.copy_within(header_end..filled, 0);
                            filled -= header_end;
                        }
                    });
                }
            }
        }
    });
    (addr, stop)
}

#[tokio::test]
#[ignore = "run through scripts/benchmarks/bench-api.ps1"]
async fn api_response_throughput() {
    let live_creds = check_live_vault();
    let live_vault_valid = live_creds.is_some();
    let mode = std::env::var("SUONELO_BENCH_API_MODE").unwrap_or_else(|_| "loopback".to_owned());

    if mode == "live" {
        let creds = live_creds.expect("validated live credentials in vault required for live mode");
        let client = QobuzClient::new().expect("client");
        let mut latencies = Vec::new();
        let t0 = Instant::now();
        let page = client
            .fetch_explore_page(ExploreCategory::NewReleases, &[], 0, &creds)
            .await
            .expect("live explore new releases");
        latencies.push(t0.elapsed().as_secs_f64() * 1_000.0);

        let t1 = Instant::now();
        let _ = client
            .fetch_explore_page(ExploreCategory::Playlists, &[], 0, &creds)
            .await
            .expect("live explore playlists");
        latencies.push(t1.elapsed().as_secs_f64() * 1_000.0);

        let t2 = Instant::now();
        let _ = client
            .search_catalog("coltrane", &creds)
            .await
            .expect("live search");
        latencies.push(t2.elapsed().as_secs_f64() * 1_000.0);

        let t3 = Instant::now();
        let _ = client
            .suggest_catalog("coltrane", &creds)
            .await
            .expect("live suggest");
        latencies.push(t3.elapsed().as_secs_f64() * 1_000.0);

        if let Some(first) = page.items.first() {
            let t4 = Instant::now();
            let _ = client
                .fetch_album_detail(&first.id, 0, &creds)
                .await
                .expect("live album detail");
            latencies.push(t4.elapsed().as_secs_f64() * 1_000.0);
        }

        let total_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        let count = latencies.len();
        latencies.sort_by(f64::total_cmp);
        emit_bench_json(json!({
            "mode": "live",
            "live_vault_valid": live_vault_valid,
            "requests": count,
            "api_total_ms": total_ms,
            "search_pipeline_ms": 0.0,
            "total_ms": total_ms,
            "req_per_sec": count as f64 / (total_ms / 1_000.0),
            "p50_ms": latencies[count / 2],
            "p95_ms": latencies[(count * 95).div_ceil(100) - 1],
        }));
        return;
    }

    let (addr, stop_server) = spawn_loopback_qobuz().await;
    let client = QobuzClient::for_bench(format!("http://{addr}/")).expect("bench qobuz client");
    let dir = tempfile::tempdir().expect("tempdir");
    let app = App::initialize_root_with_qobuz(dir.path().to_path_buf(), client.clone())
        .expect("app init");
    let creds = Credentials {
        token: "bench-token".into(),
        app_id: "123456789".into(),
        app_secret: "bench-secret".into(),
        transport: TokenTransport::HeaderOnly,
        access_mode: AccessMode::Full,
        #[cfg(target_os = "macos")]
        app_pair_discovered: false,
    };
    {
        let mut state = app.state();
        state.account = Some(creds.clone());
        state.fingerprint = Some("bench-fp".into());
    }

    let mut latencies = Vec::with_capacity(100);
    let budget = RetryBudget::validation();
    let api_start = Instant::now();
    for i in 0..20 {
        let req_start = Instant::now();
        let _ = client
            .fetch_explore_page(ExploreCategory::NewReleases, &[], 0, &creds)
            .await
            .expect("albums");
        latencies.push(req_start.elapsed().as_secs_f64() * 1_000.0);

        let req_start = Instant::now();
        let _ = client
            .fetch_explore_page(ExploreCategory::Playlists, &[], 0, &creds)
            .await
            .expect("playlists");
        latencies.push(req_start.elapsed().as_secs_f64() * 1_000.0);

        let req_start = Instant::now();
        let _ = client
            .fetch_album_detail("salb_000", 0, &creds)
            .await
            .expect("detail");
        latencies.push(req_start.elapsed().as_secs_f64() * 1_000.0);

        let req_start = Instant::now();
        let _ = client
            .search_catalog(&format!("blue {i}"), &creds)
            .await
            .expect("search");
        latencies.push(req_start.elapsed().as_secs_f64() * 1_000.0);

        let req_start = Instant::now();
        #[cfg(not(target_os = "macos"))]
        let _ = client
            .negotiate_stream("500001", 4, true, &creds, &budget)
            .await
            .expect("stream");
        #[cfg(target_os = "macos")]
        let _ = (
            &budget,
            client
                .suggest_catalog("blue", &creds)
                .await
                .expect("suggest"),
        );
        latencies.push(req_start.elapsed().as_secs_f64() * 1_000.0);
    }
    let api_total_ms = api_start.elapsed().as_secs_f64() * 1_000.0;

    let search_start = Instant::now();
    for seq in 1..=5u64 {
        let base_seq = seq * 10;
        let q_start: search::Query = serde_json::from_value(json!({
            "sequence": base_seq,
            "generation": base_seq,
            "query": "blue horizon",
            "genres": [],
            "sort": "relevance",
            "kind": "album",
            "action": "start",
            "cursor": null
        }))
        .expect("query start");
        let _ = search::query(&app, q_start).await.expect("search start");
        let q_sort: search::Query = serde_json::from_value(json!({
            "sequence": base_seq + 1,
            "generation": base_seq,
            "query": "blue horizon",
            "genres": [],
            "sort": "name_asc",
            "kind": "track",
            "action": "sort",
            "cursor": null
        }))
        .expect("query sort");
        let _ = search::query(&app, q_sort).await.expect("search sort");
        let q_filter: search::Query = serde_json::from_value(json!({
            "sequence": base_seq + 2,
            "generation": base_seq,
            "query": "blue horizon",
            "genres": [80],
            "sort": "date",
            "kind": "artist",
            "action": "filter",
            "cursor": null
        }))
        .expect("query filter");
        let _ = search::query(&app, q_filter).await.expect("search filter");
        let detail_req: search::DetailRequest = serde_json::from_value(json!({
            "sequence": base_seq + 3,
            "generation": base_seq,
            "key": { "kind": "album", "id": "salb_000" },
            "cursor": null,
            "retry": false
        }))
        .expect("detail request");
        let _ = search::detail(&app, detail_req)
            .await
            .expect("search detail");
        let _ = search::suggest::suggest(&app, base_seq, "blue".into())
            .await
            .expect("search suggest");
        let _ = explore::feed(
            &app,
            ExploreFeedRequest {
                sequence: seq,
                category: ExploreCategory::NewReleases,
                genres: vec![],
                offset: 0,
                refresh: seq == 1,
            },
        )
        .await
        .expect("explore feed");
    }
    let search_pipeline_ms = search_start.elapsed().as_secs_f64() * 1_000.0;

    let total_ms = api_total_ms + search_pipeline_ms;
    let count = latencies.len();
    latencies.sort_by(f64::total_cmp);
    stop_server.cancel();
    app.shutdown().await;

    emit_bench_json(json!({
        "mode": "loopback",
        "live_vault_valid": live_vault_valid,
        "requests": count,
        "api_total_ms": api_total_ms,
        "search_pipeline_ms": search_pipeline_ms,
        "total_ms": total_ms,
        "req_per_sec": count as f64 / (api_total_ms / 1_000.0),
        "p50_ms": latencies[count / 2],
        "p95_ms": latencies[(count * 95).div_ceil(100) - 1],
    }));
}
