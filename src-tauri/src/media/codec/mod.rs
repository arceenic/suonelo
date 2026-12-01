mod encoder;
mod lpc_simd;
mod rice;
#[cfg(test)]
mod resource_test;
#[cfg(test)]
mod tests;

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::Path,
    time::{Duration, Instant},
};

use decibri_decode::{DecodeError, FlacStreamDecoder, FlacStreamInfo, StreamSource};
use md5::{Digest, Md5};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::MediaError;

pub(super) const CODEC_DEADLINE: Duration = Duration::from_secs(1_800);
pub(super) const STREAMINFO_PREFIX: [u8; 8] = *b"fLaC\0\0\0\x22";
pub(super) const STREAMINFO_SIZE: usize = 42;
pub(super) const MD5_OFFSET: usize = 26;
pub(super) const COUNT_OFFSET: usize = 21;
pub(super) const MAX_SAMPLES: u64 = (1 << 36) - 1;
pub(super) const READ_BUFFER_BYTES: usize = 64 * 1024;
pub(super) const PCM_BATCH_SAMPLES: usize = 128 * 1024;
pub(super) const MAX_FRAMES_PER_BATCH: usize = 32;
pub(super) static CODEC_WORKERS: Semaphore = Semaphore::const_new(2);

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

pub(in crate::media) async fn encode(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let input = input.to_owned();
    let output = output.to_owned();
    run(cancel, move |work| encoder::encode_file(&input, &output, &work)).await
}

// Retained for scripts/measure-flac.ps1 and codec::tests reference parity.
#[cfg(test)]
pub(super) async fn repair(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    let input = input.to_owned();
    let output = output.to_owned();
    run(cancel, move |work| repair_file(&input, &output, work)).await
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

#[cfg(test)]
fn repair_file(input: &Path, output: &Path, work: Work<'_>) -> Result<(), MediaError> {
    use std::{fs::OpenOptions, io::{Seek, SeekFrom, Write}};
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
    stage.seek(SeekFrom::Start(COUNT_OFFSET as u64)).map_err(MediaError::disk)?;
    stage.write_all(&prefix[COUNT_OFFSET..]).map_err(MediaError::disk)?;
    stage.flush().map_err(MediaError::disk)?;
    work.check()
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

pub(super) fn parse_streaminfo_prefix(
    prefix: &[u8; STREAMINFO_SIZE],
    verification: bool,
) -> Result<FlacStreamInfo, MediaError> {
    let decode_error = |error: DecodeError| invalid(verification, error);
    let mut marker = [0; 8];
    marker.copy_from_slice(&prefix[..8]);
    marker[4] &= 0x7f;
    if marker != STREAMINFO_PREFIX {
        return Err(invalid(
            verification,
            "The FLAC STREAMINFO block is missing or invalid.",
        ));
    }
    let info = FlacStreamInfo::from_block(&prefix[8..]).map_err(decode_error)?;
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

fn scan_hash_samples(samples: &mut Vec<f32>, scale: f32, width: usize, pcm: &mut Vec<u8>, hasher: &mut Md5) {
    pcm.clear();
    for sample in samples.drain(..) {
        pcm.extend_from_slice(&((sample * scale) as i32).to_le_bytes()[..width]);
    }
    hasher.update(pcm);
}

fn scan(
    file: &mut File,
    work: &Work<'_>,
    verification: bool,
) -> Result<[u8; STREAMINFO_SIZE], MediaError> {
    let decode_error = |error: DecodeError| invalid(verification, error);
    let mut file = BufReader::with_capacity(READ_BUFFER_BYTES, file);
    let mut prefix = [0; STREAMINFO_SIZE];
    file.read_exact(&mut prefix).map_err(|e| io_error(e, verification))?;
    let info = parse_streaminfo_prefix(&prefix, verification)?;
    let mut decoder_header = prefix;
    set_sample_count(&mut decoder_header, 0);
    let mut decoder = FlacStreamDecoder::new();
    decoder.push(&decoder_header).map_err(decode_error)?;
    let (scale, width) = ((1u32 << (info.bits_per_sample - 1)) as f32, usize::from(info.bits_per_sample.div_ceil(8)));
    let max_frame = usize::from(info.max_block_size) * usize::from(info.spec.channels);
    let frame_budget = (PCM_BATCH_SAMPLES / max_frame).clamp(1, MAX_FRAMES_PER_BATCH);
    let (mut samples, mut hasher, mut count, mut pcm) = (Vec::new(), Md5::new(), 0u64, Vec::new());
    loop {
        work.check()?;
        let data = file.fill_buf().map_err(MediaError::disk)?;
        if data.is_empty() { break; }
        let consumed = decoder.push(decoder_batch(data, frame_budget)).map_err(decode_error)?;
        let frames = decoder.pull(&mut samples, usize::MAX).map_err(decode_error)?;
        if consumed == 0 && frames == 0 {
            return Err(invalid(verification, "The FLAC decoder stopped before the end of the stream."));
        }
        file.consume(consumed);
        count += frames as u64;
        if count > MAX_SAMPLES || info.total_samples.is_some_and(|expected| count > expected) {
            return Err(invalid(verification, "The FLAC sample count does not match its header."));
        }
        scan_hash_samples(&mut samples, scale, width, &mut pcm, &mut hasher);
    }
    work.check()?;
    let remaining = decoder.finish(&mut samples).map_err(decode_error)?;
    if remaining != 0 || count == 0 || info.total_samples.is_some_and(|expected| count != expected) {
        return Err(invalid(verification, "The FLAC sample count does not match its header."));
    }
    let digest: [u8; 16] = hasher.finalize().into();
    if digest == [0; 16] || info.md5.is_some_and(|expected| digest != expected) {
        return Err(invalid(verification, "The FLAC PCM checksum does not match."));
    }
    set_sample_count(&mut prefix, count);
    prefix[MD5_OFFSET..].copy_from_slice(&digest);
    Ok(prefix)
}
