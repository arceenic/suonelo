mod bitstream;
mod crc;
mod decoder;
mod encoder;
mod frame_enc;
mod lpc_kernels;
mod lpc_simd;
#[cfg(test)]
mod resource_test;
mod rice;
mod subframe_dec;
#[cfg(test)]
mod tests;

use std::{
    fs::File,
    io,
    path::Path,
    time::{Duration, Instant},
};

use md5::{Digest, Md5};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::MediaError;
use decoder::{FlacReader, StreamInfo, hash_interleaved_pcm};

pub(super) const CODEC_DEADLINE: Duration = Duration::from_secs(1_800);
pub(super) const STREAMINFO_PREFIX: [u8; 8] = *b"fLaC\0\0\0\x22";
pub(super) const STREAMINFO_SIZE: usize = 42;
pub(super) const MD5_OFFSET: usize = 26;
pub(super) const COUNT_OFFSET: usize = 21;
pub(super) const MAX_SAMPLES: u64 = (1 << 36) - 1;
pub(super) const READ_BUFFER_BYTES: usize = 64 * 1024;
#[cfg(test)]
pub(super) const PCM_BATCH_SAMPLES: usize = 128 * 1024;
pub(super) static CODEC_WORKERS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug)]
pub(in crate::media) struct EncodedFlacInfo {
    pub(in crate::media) sample_rate: u32,
    pub(in crate::media) channels: u8,
    pub(in crate::media) bit_depth: u8,
    pub(in crate::media) samples: u64,
    pub(in crate::media) checksum: [u8; 16],
    pub(in crate::media) audio_offset: u64,
}

pub(super) struct Work<'a> {
    cancel: &'a CancellationToken,
    deadline: Instant,
}

impl Work<'_> {
    pub(super) fn check(&self) -> Result<(), MediaError> {
        if self.cancel.is_cancelled() {
            return Err(MediaError::cancelled());
        }
        if Instant::now() >= self.deadline {
            return Err(MediaError::new(
                "flac_timeout",
                "FLAC processing exceeded its time limit.",
                true,
            ));
        }
        Ok(())
    }
}

pub(super) async fn run(
    cancel: &CancellationToken,
    work: impl FnOnce(Work<'_>) -> Result<(), MediaError> + Send + 'static,
) -> Result<(), MediaError> {
    run_value(cancel, work).await
}

async fn run_value<T: Send + 'static>(
    cancel: &CancellationToken,
    work: impl FnOnce(Work<'_>) -> Result<T, MediaError> + Send + 'static,
) -> Result<T, MediaError> {
    let permit = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(MediaError::cancelled()),
        permit = CODEC_WORKERS.acquire() => permit.expect("codec semaphore never closes"),
    };
    let token = cancel.child_token();
    let _cancel_on_drop = token.clone().drop_guard();
    super::blocking(move || {
        let _permit = permit;
        let state = Work {
            cancel: &token,
            deadline: Instant::now() + CODEC_DEADLINE,
        };
        state.check()?;
        work(state)
    })
    .await
}

pub(in crate::media) async fn encode_with_padding(
    input: &Path,
    output: &Path,
    padding_bytes: usize,
    cancel: &CancellationToken,
) -> Result<EncodedFlacInfo, MediaError> {
    let input = input.to_owned();
    let output = output.to_owned();
    run_value(cancel, move |work| {
        encoder::encode_file_with_padding(&input, &output, padding_bytes, &work)
    })
    .await
}

pub(in crate::media) fn verify_sync(path: &Path) -> Result<(), MediaError> {
    let cancel = CancellationToken::new();
    let work = Work {
        cancel: &cancel,
        deadline: Instant::now() + CODEC_DEADLINE,
    };
    let mut file = File::open(path).map_err(MediaError::disk)?;
    scan(&mut file, &work, true).map(|_| ())
}

pub(in crate::media) async fn verify(
    path: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let path = path.to_owned();
    run(cancel, move |work| {
        let mut file = File::open(path).map_err(MediaError::disk)?;
        scan(&mut file, &work, true).map(|_| ())
    })
    .await
}

pub(super) fn invalid(verification: bool, detail: impl std::fmt::Display) -> MediaError {
    if verification {
        MediaError::new(
            "flac_verification",
            format!("The finalized FLAC could not be verified. {detail}"),
            true,
        )
    } else {
        MediaError::new(
            "flac_source",
            format!("The downloaded FLAC could not be encoded. {detail}"),
            false,
        )
    }
}

pub(super) fn io_error(error: io::Error, verification: bool) -> MediaError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        invalid(verification, "The FLAC stream is truncated.")
    } else {
        MediaError::disk(error)
    }
}

pub(super) fn set_sample_count(prefix: &mut [u8; STREAMINFO_SIZE], count: u64) {
    let bytes = count.to_be_bytes();
    prefix[COUNT_OFFSET] = (prefix[COUNT_OFFSET] & 0xf0) | bytes[3];
    prefix[COUNT_OFFSET + 1..MD5_OFFSET].copy_from_slice(&bytes[4..]);
}

fn parse_streaminfo_prefix(
    prefix: &[u8; STREAMINFO_SIZE],
    verification: bool,
) -> Result<StreamInfo, MediaError> {
    let mut marker = [0; 8];
    marker.copy_from_slice(&prefix[..8]);
    marker[4] &= 0x7f;
    if marker != STREAMINFO_PREFIX {
        return Err(invalid(
            verification,
            "The FLAC STREAMINFO block is missing or invalid.",
        ));
    }
    let info = StreamInfo::from_block(&prefix[8..]).map_err(|msg| invalid(verification, msg))?;
    if info.bits_per_sample > 24 {
        return Err(invalid(
            verification,
            "FLAC encoding and verification support up to 24 bits per sample.",
        ));
    }
    if verification && info.md5.is_none() {
        return Err(invalid(true, "The FLAC has no PCM checksum."));
    }
    Ok(info)
}

fn scan(
    file: &mut File,
    work: &Work<'_>,
    verification: bool,
) -> Result<[u8; STREAMINFO_SIZE], MediaError> {
    let (mut flac, mut prefix, info, _) = FlacReader::open(file, false, verification, work)?;
    let channels = usize::from(info.channels);
    let width = usize::from(info.bits_per_sample.div_ceil(8));
    let mut dec_chans: Vec<Vec<i32>> = (0..channels)
        .map(|_| Vec::with_capacity(usize::from(info.max_block_size)))
        .collect();
    let mut md5_stage = Vec::with_capacity(usize::from(info.max_block_size) * channels * width);
    let mut hasher = Md5::new();
    let mut count = 0u64;
    while let Some(got) = flac.read_frame(&mut dec_chans, work)? {
        count += got as u64;
        if count > MAX_SAMPLES || info.total_samples.is_some_and(|expected| count > expected) {
            return Err(invalid(
                verification,
                "The FLAC sample count does not match its header.",
            ));
        }
        hash_interleaved_pcm(
            &dec_chans,
            channels,
            got,
            width,
            &mut md5_stage,
            &mut hasher,
        );
    }
    work.check()?;
    if count == 0 || info.total_samples.is_some_and(|expected| count != expected) {
        return Err(invalid(
            verification,
            "The FLAC sample count does not match its header.",
        ));
    }
    let digest: [u8; 16] = hasher.finalize().into();
    if digest == [0; 16] || info.md5.is_some_and(|expected| digest != expected) {
        return Err(invalid(
            verification,
            "The FLAC PCM checksum does not match.",
        ));
    }
    set_sample_count(&mut prefix, count);
    prefix[MD5_OFFSET..].copy_from_slice(&digest);
    Ok(prefix)
}

#[cfg(test)]
pub(in crate::media) async fn encode(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let input = input.to_owned();
    let output = output.to_owned();
    run(cancel, move |work| {
        encoder::encode_file_with_padding(&input, &output, 0, &work).map(|_| ())
    })
    .await
}

#[cfg(test)]
// Retained for scripts/tests/measure-flac.ps1 and codec::tests reference parity.
pub(super) async fn repair(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let input = input.to_owned();
    let output = output.to_owned();
    run(cancel, move |work| repair_file(&input, &output, work)).await
}

#[cfg(test)]
fn repair_file(input: &Path, output: &Path, work: Work<'_>) -> Result<(), MediaError> {
    use std::{
        fs::OpenOptions,
        io::{Read, Seek, SeekFrom, Write},
    };
    let input_path = input.canonicalize().map_err(MediaError::disk)?;
    let output_path = output.canonicalize().map_err(MediaError::disk)?;
    if input_path == output_path {
        return Err(invalid(false, "A separate repair stage is required."));
    }
    let mut source = File::open(input_path).map_err(MediaError::disk)?;
    let mut stage = OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(true)
        .open(output_path)
        .map_err(MediaError::disk)?;
    let mut bytes = [0; 64 * 1024];
    loop {
        work.check()?;
        let count = source.read(&mut bytes).map_err(MediaError::disk)?;
        if count == 0 {
            break;
        }
        stage.write_all(&bytes[..count]).map_err(MediaError::disk)?;
    }
    stage.rewind().map_err(MediaError::disk)?;
    let prefix = scan(&mut stage, &work, false)?;
    work.check()?;
    stage
        .seek(SeekFrom::Start(COUNT_OFFSET as u64))
        .map_err(MediaError::disk)?;
    stage
        .write_all(&prefix[COUNT_OFFSET..])
        .map_err(MediaError::disk)?;
    stage.flush().map_err(MediaError::disk)?;
    work.check()
}

#[cfg(test)]
pub(super) fn decoder_batch(data: &[u8], frame_budget: usize) -> &[u8] {
    let end = data
        .windows(2)
        .enumerate()
        .filter_map(|(offset, bytes)| {
            (bytes[0] == 0xff && bytes[1] & 0xfe == 0xf8).then_some(offset)
        })
        .nth(frame_budget)
        .unwrap_or(data.len());
    &data[..end]
}
