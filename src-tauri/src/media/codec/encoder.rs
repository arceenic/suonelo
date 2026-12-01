use std::{
    collections::{BTreeMap, VecDeque},
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
    time::Duration,
};

use decibri_decode::{DecodeError, FlacStreamDecoder, FlacStreamInfo, StreamSource};
use md5::{Digest, Md5};

use super::super::MediaError;
use super::rice::{WorkerScratch, encode_frame};
use super::{
    MAX_FRAMES_PER_BATCH, MAX_SAMPLES, PCM_BATCH_SAMPLES, READ_BUFFER_BYTES, STREAMINFO_SIZE, Work,
    decoder_batch, invalid, io_error, parse_streaminfo_prefix, set_sample_count,
};

const WINDOW_BLOCKS: usize = 16;
const MAX_PRESERVED_METADATA: usize = 32 * 1024 * 1024;

struct MetadataBlock {
    kind: u8,
    data: Vec<u8>,
}

struct Shared {
    inner: Mutex<QueueState>,
    cv_decoder: Condvar,
    cv_worker: Condvar,
    cv_writer: Condvar,
}

struct QueueState {
    free_pcm: Vec<Vec<i32>>,
    free_frame: Vec<Vec<u8>>,
    ready: VecDeque<(u64, Vec<i32>)>,
    done: BTreeMap<u64, (Vec<u8>, Vec<i32>)>,
    total_frames: Option<u64>,
    error: Option<MediaError>,
}

impl Shared {
    fn new() -> Self {
        Self {
            inner: Mutex::new(QueueState {
                free_pcm: (0..WINDOW_BLOCKS).map(|_| Vec::new()).collect(),
                free_frame: (0..WINDOW_BLOCKS).map(|_| Vec::new()).collect(),
                ready: VecDeque::with_capacity(WINDOW_BLOCKS),
                done: BTreeMap::new(),
                total_frames: None,
                error: None,
            }),
            cv_decoder: Condvar::new(),
            cv_worker: Condvar::new(),
            cv_writer: Condvar::new(),
        }
    }

    fn fail(&self, error: MediaError) {
        let mut state = self.inner.lock().unwrap();
        if state.error.is_none() {
            state.error = Some(error);
        }
        self.cv_decoder.notify_all();
        self.cv_worker.notify_all();
        self.cv_writer.notify_all();
    }
}

fn canonical_output_check(input_canon: &Path, output: &Path) -> Result<(), MediaError> {
    let out_canon = match output.canonicalize() {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let name = output.file_name().ok_or_else(|| invalid(false, "Invalid output path."))?;
            PathBuf::from(parent.canonicalize().map_err(MediaError::disk)?).join(name)
        }
        Err(err) => return Err(MediaError::disk(err)),
    };
    if out_canon == input_canon {
        return Err(invalid(false, "A separate encode stage is required."));
    }
    Ok(())
}

fn read_chunked(
    reader: &mut BufReader<File>,
    len: usize,
    work: &Work<'_>,
    keep: bool,
) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    let mut scratch = [0u8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        work.check()?;
        let n = left.min(scratch.len());
        reader.read_exact(&mut scratch[..n]).map_err(|e| io_error(e, false))?;
        if keep {
            out.extend_from_slice(&scratch[..n]);
        }
        left -= n;
    }
    Ok(out)
}

fn read_header_and_metadata(
    reader: &mut BufReader<File>,
    work: &Work<'_>,
) -> Result<([u8; STREAMINFO_SIZE], FlacStreamInfo, Vec<MetadataBlock>), MediaError> {
    let mut prefix = [0u8; STREAMINFO_SIZE];
    reader.read_exact(&mut prefix).map_err(|e| io_error(e, false))?;
    let info = parse_streaminfo_prefix(&prefix, false)?;
    let mut last = (prefix[4] & 0x80) != 0;
    let mut blocks = Vec::new();
    let mut kept_bytes = 0usize;
    while !last {
        work.check()?;
        let mut hdr = [0u8; 4];
        reader.read_exact(&mut hdr).map_err(|e| io_error(e, false))?;
        last = (hdr[0] & 0x80) != 0;
        let kind = hdr[0] & 0x7f;
        let len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | (hdr[3] as usize);
        if kind == 0 || kind == 127 {
            return Err(invalid(false, "The FLAC metadata block header is invalid."));
        }
        let keep = matches!(kind, 2 | 4 | 5 | 6);
        if keep {
            kept_bytes = kept_bytes.saturating_add(len);
            if kept_bytes > MAX_PRESERVED_METADATA {
                return Err(invalid(false, "FLAC metadata exceeds maximum size."));
            }
        }
        let data = read_chunked(reader, len, work, keep)?;
        if keep {
            blocks.push(MetadataBlock { kind, data });
        }
    }
    Ok((prefix, info, blocks))
}

fn write_initial_header(
    writer: &mut BufWriter<File>,
    prefix: &[u8; STREAMINFO_SIZE],
    metadata: &[MetadataBlock],
) -> Result<(), MediaError> {
    let mut header = *prefix;
    header[4] = if metadata.is_empty() { 0x80 } else { 0x00 };
    writer.write_all(&header).map_err(MediaError::disk)?;
    for (idx, block) in metadata.iter().enumerate() {
        let last_flag = if idx + 1 == metadata.len() { 0x80 } else { 0x00 };
        let len = (block.data.len() as u32).to_be_bytes();
        writer
            .write_all(&[last_flag | block.kind, len[1], len[2], len[3]])
            .map_err(MediaError::disk)?;
        writer.write_all(&block.data).map_err(MediaError::disk)?;
    }
    Ok(())
}

fn append_pcm_and_hash(
    samples: &[f32],
    scale: f32,
    width: usize,
    pcm_out: &mut Vec<i32>,
    md5_stage: &mut Vec<u8>,
    hasher: &mut Md5,
) {
    md5_stage.clear();
    md5_stage.reserve(samples.len() * width);
    match width {
        1 => {
            for &s in samples {
                let v = (s * scale) as i32;
                pcm_out.push(v);
                md5_stage.push(v as u8);
            }
        }
        2 => {
            for &s in samples {
                let v = (s * scale) as i32;
                pcm_out.push(v);
                md5_stage.extend_from_slice(&(v as i16).to_le_bytes());
            }
        }
        _ => {
            for &s in samples {
                let v = (s * scale) as i32;
                pcm_out.push(v);
                let b = v.to_le_bytes();
                md5_stage.extend_from_slice(&[b[0], b[1], b[2]]);
            }
        }
    }
    hasher.update(md5_stage);
}

fn acquire_pcm_buf(shared: &Shared, work: &Work<'_>) -> Result<Vec<i32>, MediaError> {
    let mut state = shared.inner.lock().unwrap();
    loop {
        if let Some(ref err) = state.error {
            return Err(err.clone());
        }
        if let Some(mut buf) = state.free_pcm.pop() {
            buf.clear();
            return Ok(buf);
        }
        let (guard, _) = shared.cv_decoder.wait_timeout(state, Duration::from_millis(5)).unwrap();
        state = guard;
        drop(state);
        work.check()?;
        state = shared.inner.lock().unwrap();
    }
}

fn submit_block(shared: &Shared, frame_index: u64, buf: Vec<i32>) {
    let mut state = shared.inner.lock().unwrap();
    state.ready.push_back((frame_index, buf));
    shared.cv_worker.notify_one();
}

fn run_decoder(
    reader: &mut BufReader<File>,
    prefix: &[u8; STREAMINFO_SIZE],
    info: FlacStreamInfo,
    block_size: usize,
    shared: &Shared,
    work: &Work<'_>,
) -> Result<(u64, [u8; 16]), MediaError> {
    let decode_err = |err: DecodeError| invalid(false, err);
    let mut dec_hdr = *prefix;
    dec_hdr[4] |= 0x80;
    set_sample_count(&mut dec_hdr, 0);
    let mut decoder = FlacStreamDecoder::new();
    decoder.push(&dec_hdr).map_err(decode_err)?;

    let channels = usize::from(info.spec.channels);
    let width = usize::from(info.bits_per_sample.div_ceil(8));
    let scale = (1u32 << (info.bits_per_sample - 1)) as f32;
    let frame_budget = (PCM_BATCH_SAMPLES / (usize::from(info.max_block_size) * channels))
        .clamp(1, MAX_FRAMES_PER_BATCH);
    let target_len = block_size * channels;

    let mut samples = Vec::new();
    let mut md5_stage = Vec::new();
    let mut hasher = Md5::new();
    let mut count = 0u64;
    let mut frame_index = 0u64;
    let mut cur_buf = acquire_pcm_buf(shared, work)?;

    loop {
        work.check()?;
        let data = reader.fill_buf().map_err(MediaError::disk)?;
        if data.is_empty() {
            break;
        }
        let consumed = decoder.push(decoder_batch(data, frame_budget)).map_err(decode_err)?;
        let mut pulled_any = false;
        loop {
            let need_frames = (target_len - cur_buf.len()) / channels;
            let got = decoder.pull(&mut samples, need_frames).map_err(decode_err)?;
            if got == 0 {
                break;
            }
            pulled_any = true;
            count += got as u64;
            if count > MAX_SAMPLES || info.total_samples.is_some_and(|exp| count > exp) {
                return Err(invalid(false, "The FLAC sample count does not match its header."));
            }
            append_pcm_and_hash(&samples, scale, width, &mut cur_buf, &mut md5_stage, &mut hasher);
            samples.clear();
            if cur_buf.len() == target_len {
                submit_block(shared, frame_index, cur_buf);
                frame_index += 1;
                cur_buf = acquire_pcm_buf(shared, work)?;
            }
        }
        if consumed == 0 && !pulled_any {
            return Err(invalid(false, "The FLAC decoder stopped before the end of the stream."));
        }
        reader.consume(consumed);
    }

    work.check()?;
    let remaining = decoder.finish(&mut samples).map_err(decode_err)?;
    if remaining != 0 || count == 0 || info.total_samples.is_some_and(|exp| count != exp) {
        return Err(invalid(false, "The FLAC sample count does not match its header."));
    }
    let digest: [u8; 16] = hasher.finalize().into();
    if digest == [0; 16] || info.md5.is_some_and(|exp| digest != exp) {
        return Err(invalid(false, "The FLAC PCM checksum does not match."));
    }
    if !cur_buf.is_empty() {
        submit_block(shared, frame_index, cur_buf);
        frame_index += 1;
    } else {
        shared.inner.lock().unwrap().free_pcm.push(cur_buf);
    }
    let mut state = shared.inner.lock().unwrap();
    state.total_frames = Some(frame_index);
    shared.cv_worker.notify_all();
    shared.cv_writer.notify_all();
    Ok((count, digest))
}

fn run_worker(shared: &Shared, channels: usize, bits: u32, sample_rate: u32) {
    let mut scratch = WorkerScratch::new();
    loop {
        let (idx, pcm, mut frame_buf) = {
            let mut state = shared.inner.lock().unwrap();
            loop {
                if state.error.is_some() {
                    return;
                }
                if let Some(item) = state.ready.pop_front() {
                    let fb = state.free_frame.pop().unwrap_or_default();
                    break (item.0, item.1, fb);
                }
                if state.total_frames.is_some() {
                    return;
                }
                state = shared.cv_worker.wait(state).unwrap();
            }
        };
        encode_frame(&pcm, channels, bits, sample_rate, idx, &mut frame_buf, &mut scratch);
        let mut state = shared.inner.lock().unwrap();
        state.done.insert(idx, (frame_buf, pcm));
        shared.cv_writer.notify_one();
    }
}

fn write_ordered_frames(
    shared: &Shared,
    writer: &mut BufWriter<File>,
    work: &Work<'_>,
) -> Result<(u32, u32), MediaError> {
    let mut next_write = 0u64;
    let mut min_frame = u32::MAX;
    let mut max_frame = 0u32;
    loop {
        work.check()?;
        let (frame_buf, mut pcm_buf) = {
            let mut state = shared.inner.lock().unwrap();
            loop {
                if let Some(err) = state.error.take() {
                    return Err(err);
                }
                if state.total_frames.is_some_and(|total| next_write == total) {
                    return Ok((if min_frame == u32::MAX { 0 } else { min_frame }, max_frame));
                }
                if let Some(pair) = state.done.remove(&next_write) {
                    break pair;
                }
                let (guard, _) = shared.cv_writer.wait_timeout(state, Duration::from_millis(5)).unwrap();
                state = guard;
                drop(state);
                work.check()?;
                state = shared.inner.lock().unwrap();
            }
        };
        let len = frame_buf.len().min(0xFF_FFFF) as u32;
        min_frame = min_frame.min(len);
        max_frame = max_frame.max(len);
        writer.write_all(&frame_buf).map_err(MediaError::disk)?;
        pcm_buf.clear();
        let mut state = shared.inner.lock().unwrap();
        state.free_pcm.push(pcm_buf);
        state.free_frame.push(frame_buf);
        shared.cv_decoder.notify_one();
        next_write += 1;
    }
}

fn finalize_streaminfo(
    mut writer: BufWriter<File>,
    info: FlacStreamInfo,
    block_size: u16,
    min_frame: u32,
    max_frame: u32,
    total_samples: u64,
    md5: [u8; 16],
) -> Result<(), MediaError> {
    writer.flush().map_err(MediaError::disk)?;
    let mut file = writer.into_inner().map_err(|e| MediaError::disk(e.into_error()))?;
    file.seek(SeekFrom::Start(8)).map_err(MediaError::disk)?;
    let mut body = [0u8; 34];
    body[0..2].copy_from_slice(&block_size.to_be_bytes());
    body[2..4].copy_from_slice(&block_size.to_be_bytes());
    body[4..7].copy_from_slice(&min_frame.to_be_bytes()[1..]);
    body[7..10].copy_from_slice(&max_frame.to_be_bytes()[1..]);
    let props = (u64::from(info.spec.sample_rate) << 44)
        | (u64::from(info.spec.channels - 1) << 41)
        | (u64::from(info.bits_per_sample - 1) << 36)
        | (total_samples & ((1u64 << 36) - 1));
    body[10..18].copy_from_slice(&props.to_be_bytes());
    body[18..34].copy_from_slice(&md5);
    file.write_all(&body).map_err(MediaError::disk)?;
    file.flush().map_err(MediaError::disk)
}

pub(super) fn encode_file(input: &Path, output: &Path, work: &Work<'_>) -> Result<(), MediaError> {
    let input_canon = input.canonicalize().map_err(MediaError::disk)?;
    canonical_output_check(&input_canon, output)?;
    let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES * 2, File::open(input_canon).map_err(MediaError::disk)?);
    let (prefix, info, metadata) = read_header_and_metadata(&mut reader, work)?;
    let block_size = if info.spec.sample_rate <= 48_000 { 4096usize } else { 8192usize };
    let out_file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(output).map_err(MediaError::disk)?;
    let mut writer = BufWriter::with_capacity(READ_BUFFER_BYTES * 2, out_file);
    write_initial_header(&mut writer, &prefix, &metadata)?;

    let shared = Shared::new();
    let workers = std::thread::available_parallelism().map(usize::from).unwrap_or(2).clamp(2, 8);
    let channels = usize::from(info.spec.channels);
    let bits = u32::from(info.bits_per_sample);
    let sr = info.spec.sample_rate;

    let (decode_res, write_res) = std::thread::scope(|scope| {
        let dec = scope.spawn(|| {
            let res = run_decoder(&mut reader, &prefix, info, block_size, &shared, work);
            if let Err(ref err) = res {
                shared.fail(err.clone());
            }
            res
        });
        for _ in 0..workers {
            scope.spawn(|| run_worker(&shared, channels, bits, sr));
        }
        let wres = write_ordered_frames(&shared, &mut writer, work);
        if let Err(ref err) = wres {
            shared.fail(err.clone());
        }
        (dec.join().unwrap_or_else(|_| Err(invalid(false, "Decoder panicked."))), wres)
    });

    let (total_samples, md5) = decode_res?;
    let (min_frame, max_frame) = write_res?;
    finalize_streaminfo(writer, info, block_size as u16, min_frame, max_frame, total_samples, md5)?;
    work.check()
}
