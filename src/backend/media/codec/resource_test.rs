use std::{
    io::{BufWriter, Write},
    path::PathBuf,
    sync::mpsc,
};

use decibri_decode::{AudioSpec, FlacWriter};
use tokio::sync::oneshot;

use super::*;

#[test]
#[ignore = "run through scripts/tests/measure-flac.ps1"]
fn generate_pcm() {
    let path = std::env::var_os("SUONELO_FLAC_PCM").unwrap();
    let seconds: u64 = std::env::var("SUONELO_FLAC_SECONDS")
        .unwrap()
        .parse()
        .unwrap();
    let mut output = BufWriter::new(File::create(path).unwrap());
    for frame in 0..192_000 * seconds {
        let left = ((frame * 697 % 4096) as i32 - 2048) * 4096;
        let right = ((frame * 149 % 8192) as i32 - 4096) * 2048 + 2047;
        output.write_all(&left.to_le_bytes()[..3]).unwrap();
        output.write_all(&right.to_le_bytes()[..3]).unwrap();
    }
    output.flush().unwrap();
}

#[tokio::test]
#[ignore = "run through scripts/tests/measure-flac.ps1"]
async fn repair_and_verify() {
    let source = PathBuf::from(std::env::var_os("SUONELO_FLAC_INPUT").unwrap());
    let jobs: usize = std::env::var("SUONELO_FLAC_JOBS").unwrap().parse().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for job in 0..jobs {
        let source = source.clone();
        tasks.spawn(async move {
            let stage = source.with_file_name(format!("native-{job}.flac"));
            File::create(&stage).unwrap();
            let cancel = CancellationToken::new();
            repair(&source, &stage, &cancel).await.unwrap();
            verify(&stage, &cancel).await.unwrap();
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
}

fn gated_worker(
    cancel: CancellationToken,
    started: oneshot::Sender<()>,
    gate: mpsc::Receiver<()>,
) -> tokio::task::JoinHandle<Result<(), MediaError>> {
    tokio::spawn(async move {
        run(&cancel, move |work| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(10)).unwrap();
            work.check()
        })
        .await
    })
}

#[tokio::test]
#[ignore = "requires an isolated test process because it saturates the global codec semaphore"]
async fn worker_bound_and_queued_cancellation() {
    let active_cancel = CancellationToken::new();
    let (first_started, wait_first) = oneshot::channel();
    let (first_release, first_gate) = mpsc::channel();
    let first = gated_worker(active_cancel.clone(), first_started, first_gate);
    let (second_started, wait_second) = oneshot::channel();
    let (second_release, second_gate) = mpsc::channel();
    let second = gated_worker(CancellationToken::new(), second_started, second_gate);

    tokio::time::timeout(Duration::from_secs(5), async {
        wait_first.await.unwrap();
        wait_second.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(CODEC_WORKERS.available_permits(), 0);

    let queued_cancel = CancellationToken::new();
    let queued = run(&queued_cancel, |_| panic!("cancelled queued job started"));
    tokio::pin!(queued);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut queued)
            .await
            .is_err()
    );

    queued_cancel.cancel();
    let queued_error = tokio::time::timeout(Duration::from_secs(1), queued)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(queued_error.code, MediaError::cancelled().code);

    active_cancel.cancel();
    assert_eq!(CODEC_WORKERS.available_permits(), 0);
    first_release.send(()).unwrap();
    assert_eq!(
        first.await.unwrap().unwrap_err().code,
        MediaError::cancelled().code
    );
    assert_eq!(CODEC_WORKERS.available_permits(), 1);

    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures/codec-24-192000-2.flac");
    verify(&fixture, &CancellationToken::new()).await.unwrap();
    second_release.send(()).unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(CODEC_WORKERS.available_permits(), 2);
}

#[cfg(windows)]
fn current_working_set_bytes() -> u64 {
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
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle for the current process.
    let proc = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
    // SAFETY: `info` is an initialized `Counters` buffer with matching size `info.cb`.
    let ok = unsafe { K32GetProcessMemoryInfo(proc.0, &mut info, info.cb) };
    assert_ne!(ok, 0);
    info.working_set_size as u64
}

#[cfg(unix)]
fn current_working_set_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `usage.as_mut_ptr()` points to valid writable storage for `libc::rusage`.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: `getrusage` returned 0, initializing `usage`.
    let maxrss = unsafe { usage.assume_init().ru_maxrss } as u64;
    if cfg!(target_os = "macos") {
        maxrss
    } else {
        maxrss * 1024
    }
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
#[ignore = "run in release mode for timing, compression ratio, and working-set checks"]
async fn encode_ratio_speed_working_set_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let samples = correlated_24_192_samples(30);
    let input = dir.path().join("input_30s.flac");
    let raw = FlacWriter::new(AudioSpec::new(192_000, 2), 24)
        .with_level(0)
        .to_bytes(&samples)
        .unwrap();
    std::fs::write(&input, &raw).unwrap();

    let xiph_out = dir.path().join("xiph_30s.flac");
    let baseline_bytes = if let Ok(status) = std::process::Command::new("flac")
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
        && status.success()
    {
        std::fs::metadata(&xiph_out).unwrap().len()
    } else {
        FlacWriter::new(AudioSpec::new(192_000, 2), 24)
            .with_level(8)
            .to_bytes(&samples)
            .unwrap()
            .len() as u64
    };
    drop(samples);

    let encoded = dir.path().join("native_30s.flac");
    let cancel = CancellationToken::new();
    let start = Instant::now();
    encode(&input, &encoded, &cancel).await.unwrap();
    let elapsed = start.elapsed();
    let native_bytes = std::fs::metadata(&encoded).unwrap().len();
    let ratio = native_bytes as f64 / baseline_bytes as f64;
    eprintln!(
        "30s 24/192 stereo: elapsed={:.3}s native={} baseline={} ratio={:.5}",
        elapsed.as_secs_f64(),
        native_bytes,
        baseline_bytes,
        ratio
    );
    assert!(
        ratio <= 1.002,
        "compression ratio {ratio:.5} exceeded 1.002x"
    );
    assert!(
        elapsed < Duration::from_millis(300),
        "wall time {:?} exceeded 0.30s",
        elapsed
    );
    verify(&encoded, &cancel).await.unwrap();

    let baseline_ws = current_working_set_bytes();
    let peak = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(baseline_ws));
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let peak_clone = peak.clone();
    let done_clone = done.clone();
    let monitor = std::thread::spawn(move || {
        while !done_clone.load(std::sync::atomic::Ordering::Relaxed) {
            peak_clone.fetch_max(
                current_working_set_bytes(),
                std::sync::atomic::Ordering::Relaxed,
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let mut jobs = tokio::task::JoinSet::new();
    for job in 0..3 {
        let src = input.clone();
        let dst = dir.path().join(format!("concurrent_{job}.flac"));
        jobs.spawn(async move { encode(&src, &dst, &CancellationToken::new()).await });
    }
    while let Some(res) = jobs.join_next().await {
        res.unwrap().unwrap();
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    monitor.join().unwrap();
    let peak_bytes = peak.load(std::sync::atomic::Ordering::Relaxed);
    let delta_mib = peak_bytes.saturating_sub(baseline_ws) as f64 / (1024.0 * 1024.0);
    let total_mib = peak_bytes as f64 / (1024.0 * 1024.0);
    eprintln!(
        "3 concurrent 30s 24/192 stereo jobs working set: delta={delta_mib:.2} MiB total={total_mib:.2} MiB"
    );
    assert!(
        delta_mib < 24.0,
        "working set delta {delta_mib:.2} MiB exceeded 24 MiB"
    );

    let cancel_mid = CancellationToken::new();
    let mid_out = dir.path().join("cancelled_mid.flac");
    let mid_in = input.clone();
    let mid_tok = cancel_mid.clone();
    let handle = tokio::spawn(async move { encode(&mid_in, &mid_out, &mid_tok).await });
    tokio::time::sleep(Duration::from_millis(5)).await;
    cancel_mid.cancel();
    let err = handle.await.unwrap().unwrap_err();
    assert_eq!(err.code, MediaError::cancelled().code);
    assert_eq!(CODEC_WORKERS.available_permits(), 2);
}
