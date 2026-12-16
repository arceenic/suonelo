use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{BufWriter, Seek, SeekFrom, Write},
    path::Path,
    sync::{Condvar, Mutex},
    time::Duration,
};

use md5::{Digest, Md5};

use super::super::MediaError;
use super::decoder::{FlacReader, MetadataBlock, StreamInfo, hash_interleaved_pcm};
use super::frame_enc::{WorkerScratch, encode_frame_planar};
use super::{
    EncodedFlacInfo, MAX_SAMPLES, READ_BUFFER_BYTES, STREAMINFO_SIZE, Work, invalid,
    set_sample_count,
};

const WINDOW_BLOCKS: usize = 24;

struct PlanarBlock {
    chans: Vec<Vec<i32>>,
    len: usize,
}

impl PlanarBlock {
    fn new(channels: usize, cap: usize) -> Self {
        Self {
            chans: (0..channels).map(|_| Vec::with_capacity(cap)).collect(),
            len: 0,
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        for ch in &mut self.chans {
            ch.clear();
        }
    }
}

struct Shared {
    inner: Mutex<QueueState>,
    cv_decoder: Condvar,
    cv_worker: Condvar,
    cv_writer: Condvar,
}

struct QueueState {
    free_pcm: Vec<PlanarBlock>,
    free_frame: Vec<Vec<u8>>,
    ready: VecDeque<(u64, PlanarBlock)>,
    done: Vec<Option<(Vec<u8>, PlanarBlock)>>,
    done_head: u64,
    total_frames: Option<u64>,
    error: Option<MediaError>,
}

impl Shared {
    fn new(channels: usize, block_size: usize) -> Self {
        Self {
            inner: Mutex::new(QueueState {
                free_pcm: (0..WINDOW_BLOCKS)
                    .map(|_| PlanarBlock::new(channels, block_size))
                    .collect(),
                free_frame: (0..WINDOW_BLOCKS).map(|_| Vec::new()).collect(),
                ready: VecDeque::with_capacity(WINDOW_BLOCKS),
                done: (0..WINDOW_BLOCKS).map(|_| None).collect(),
                done_head: 0,
                total_frames: None,
                error: None,
            }),
            cv_decoder: Condvar::new(),
            cv_worker: Condvar::new(),
            cv_writer: Condvar::new(),
        }
    }

    fn fail(&self, error: MediaError) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.error.is_none() {
            state.error = Some(error);
        }
        self.cv_decoder.notify_all();
        self.cv_worker.notify_all();
        self.cv_writer.notify_all();
    }
}

struct PanicGuard<'a> {
    shared: &'a Shared,
    armed: bool,
}

impl Drop for PanicGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.shared.fail(invalid(
                false,
                "FLAC encoder worker terminated unexpectedly.",
            ));
        }
    }
}

fn canonical_output_check(input_canon: &Path, output: &Path) -> Result<(), MediaError> {
    let out_canon = match output.canonicalize() {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = output
                .file_name()
                .ok_or_else(|| invalid(false, "Invalid output path."))?;
            parent.canonicalize().map_err(MediaError::disk)?.join(name)
        }
        Err(err) => return Err(MediaError::disk(err)),
    };
    if out_canon == input_canon {
        return Err(invalid(false, "A separate encode stage is required."));
    }
    Ok(())
}

fn write_initial_header(
    writer: &mut BufWriter<File>,
    prefix: &[u8; STREAMINFO_SIZE],
    metadata: &[MetadataBlock],
    padding_bytes: usize,
) -> Result<u64, MediaError> {
    let padding_len = padding_bytes.min(0xFF_FFFF);
    let has_padding = padding_len > 0;
    let mut header = *prefix;
    set_sample_count(&mut header, 0);
    header[4] = if metadata.is_empty() && !has_padding {
        0x80
    } else {
        0x00
    };
    writer.write_all(&header).map_err(MediaError::disk)?;
    let mut written = STREAMINFO_SIZE as u64;
    for (idx, block) in metadata.iter().enumerate() {
        let is_last = !has_padding && idx + 1 == metadata.len();
        let last_flag = if is_last { 0x80 } else { 0x00 };
        let len = (block.data.len() as u32).to_be_bytes();
        writer
            .write_all(&[last_flag | block.kind, len[1], len[2], len[3]])
            .map_err(MediaError::disk)?;
        writer.write_all(&block.data).map_err(MediaError::disk)?;
        written += 4 + block.data.len() as u64;
    }
    if has_padding {
        let len = (padding_len as u32).to_be_bytes();
        writer
            .write_all(&[0x81, len[1], len[2], len[3]])
            .map_err(MediaError::disk)?;
        let zeros = [0u8; 16 * 1024];
        let mut left = padding_len;
        while left > 0 {
            let n = left.min(zeros.len());
            writer.write_all(&zeros[..n]).map_err(MediaError::disk)?;
            left -= n;
        }
        written += 4 + padding_len as u64;
    }
    Ok(written)
}

fn acquire_pcm_buf(shared: &Shared, work: &Work<'_>) -> Result<PlanarBlock, MediaError> {
    let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
    loop {
        if let Some(ref err) = state.error {
            return Err(err.clone());
        }
        if let Some(mut buf) = state.free_pcm.pop() {
            buf.clear();
            return Ok(buf);
        }
        let (guard, _) = shared
            .cv_decoder
            .wait_timeout(state, Duration::from_millis(5))
            .expect("codec queue mutex poisoned");
        state = guard;
        drop(state);
        work.check()?;
        state = shared.inner.lock().expect("codec queue mutex poisoned");
    }
}

fn submit_block(shared: &Shared, frame_index: u64, buf: PlanarBlock) {
    let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
    state.ready.push_back((frame_index, buf));
    shared.cv_worker.notify_one();
}

fn run_decoder(
    mut flac: FlacReader<File>,
    info: StreamInfo,
    block_size: usize,
    shared: &Shared,
    work: &Work<'_>,
) -> Result<(u64, [u8; 16]), MediaError> {
    let channels = usize::from(info.channels);
    let width = usize::from(info.bits_per_sample.div_ceil(8));
    let mut dec_chans: Vec<Vec<i32>> = (0..channels)
        .map(|_| Vec::with_capacity(usize::from(info.max_block_size)))
        .collect();
    let mut md5_stage = Vec::with_capacity(usize::from(info.max_block_size) * channels * width);
    let mut hasher = Md5::new();
    let mut count = 0u64;
    let mut frame_index = 0u64;
    let mut cur_buf = acquire_pcm_buf(shared, work)?;

    while let Some(got) = flac.read_frame(&mut dec_chans, work)? {
        count += got as u64;
        if count > MAX_SAMPLES || info.total_samples.is_some_and(|exp| count > exp) {
            return Err(invalid(
                false,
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
        let mut offset = 0usize;
        while offset < got {
            let take = (block_size - cur_buf.len).min(got - offset);
            for (dst, src) in cur_buf.chans.iter_mut().zip(dec_chans.iter()) {
                dst.extend_from_slice(&src[offset..offset + take]);
            }
            cur_buf.len += take;
            offset += take;
            if cur_buf.len == block_size {
                submit_block(shared, frame_index, cur_buf);
                frame_index += 1;
                cur_buf = acquire_pcm_buf(shared, work)?;
            }
        }
    }

    work.check()?;
    if count == 0 || info.total_samples.is_some_and(|exp| count != exp) {
        return Err(invalid(
            false,
            "The FLAC sample count does not match its header.",
        ));
    }
    let digest: [u8; 16] = hasher.finalize().into();
    if digest == [0; 16] || info.md5.is_some_and(|exp| digest != exp) {
        return Err(invalid(false, "The FLAC PCM checksum does not match."));
    }
    if cur_buf.len > 0 {
        submit_block(shared, frame_index, cur_buf);
        frame_index += 1;
    } else {
        shared
            .inner
            .lock()
            .expect("codec queue mutex poisoned")
            .free_pcm
            .push(cur_buf);
    }
    let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
    state.total_frames = Some(frame_index);
    shared.cv_worker.notify_all();
    if frame_index == state.done_head {
        shared.cv_writer.notify_one();
    }
    Ok((count, digest))
}

fn run_worker(shared: &Shared, bits: u32, sample_rate: u32) {
    let mut guard = PanicGuard {
        shared,
        armed: true,
    };
    let mut scratch = WorkerScratch::new();
    loop {
        let (idx, pcm, mut frame_buf) = {
            let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
            loop {
                if state.error.is_some() {
                    guard.armed = false;
                    return;
                }
                if let Some(item) = state.ready.pop_front() {
                    let fb = state.free_frame.pop().unwrap_or_default();
                    break (item.0, item.1, fb);
                }
                if state.total_frames.is_some() {
                    guard.armed = false;
                    return;
                }
                state = shared
                    .cv_worker
                    .wait(state)
                    .expect("codec queue mutex poisoned");
            }
        };
        encode_frame_planar(
            &pcm.chans,
            pcm.len,
            bits,
            sample_rate,
            idx,
            &mut frame_buf,
            &mut scratch,
        );
        let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
        if state.error.is_some() {
            state.free_pcm.push(pcm);
            state.free_frame.push(frame_buf);
            guard.armed = false;
            return;
        }
        let ring_idx = (idx as usize) % WINDOW_BLOCKS;
        state.done[ring_idx] = Some((frame_buf, pcm));
        if idx == state.done_head {
            shared.cv_writer.notify_one();
        }
    }
}

fn write_ordered_frames(
    shared: &Shared,
    writer: &mut BufWriter<File>,
    work: &Work<'_>,
) -> Result<(u32, u32), MediaError> {
    let mut min_frame = u32::MAX;
    let mut max_frame = 0u32;
    loop {
        work.check()?;
        let (frame_buf, mut pcm_buf) = {
            let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
            loop {
                if let Some(ref err) = state.error {
                    return Err(err.clone());
                }
                if state
                    .total_frames
                    .is_some_and(|total| state.done_head == total)
                {
                    return Ok((if min_frame == u32::MAX { 0 } else { min_frame }, max_frame));
                }
                let ring_idx = (state.done_head as usize) % WINDOW_BLOCKS;
                if let Some(pair) = state.done[ring_idx].take() {
                    break pair;
                }
                let (guard, _) = shared
                    .cv_writer
                    .wait_timeout(state, Duration::from_millis(5))
                    .expect("codec queue mutex poisoned");
                state = guard;
                drop(state);
                work.check()?;
                state = shared.inner.lock().expect("codec queue mutex poisoned");
            }
        };
        let len = frame_buf.len().min(0xFF_FFFF) as u32;
        min_frame = min_frame.min(len);
        max_frame = max_frame.max(len);
        writer.write_all(&frame_buf).map_err(MediaError::disk)?;
        pcm_buf.clear();
        let mut state = shared.inner.lock().expect("codec queue mutex poisoned");
        state.done_head += 1;
        state.free_pcm.push(pcm_buf);
        state.free_frame.push(frame_buf);
        shared.cv_decoder.notify_one();
    }
}

fn finalize_streaminfo(
    mut writer: BufWriter<File>,
    info: StreamInfo,
    block_size: u16,
    min_frame: u32,
    max_frame: u32,
    total_samples: u64,
    md5: [u8; 16],
) -> Result<(), MediaError> {
    writer.flush().map_err(MediaError::disk)?;
    let mut file = writer
        .into_inner()
        .map_err(|e| MediaError::disk(e.into_error()))?;
    file.seek(SeekFrom::Start(8)).map_err(MediaError::disk)?;
    let mut body = [0u8; 34];
    body[0..2].copy_from_slice(&block_size.to_be_bytes());
    body[2..4].copy_from_slice(&block_size.to_be_bytes());
    body[4..7].copy_from_slice(&min_frame.to_be_bytes()[1..]);
    body[7..10].copy_from_slice(&max_frame.to_be_bytes()[1..]);
    let props = (u64::from(info.sample_rate) << 44)
        | (u64::from(info.channels - 1) << 41)
        | (u64::from(info.bits_per_sample - 1) << 36)
        | (total_samples & MAX_SAMPLES);
    body[10..18].copy_from_slice(&props.to_be_bytes());
    body[18..34].copy_from_slice(&md5);
    file.write_all(&body).map_err(MediaError::disk)?;
    file.flush().map_err(MediaError::disk)
}

pub(super) fn encode_file_with_padding(
    input: &Path,
    output: &Path,
    padding_bytes: usize,
    work: &Work<'_>,
) -> Result<EncodedFlacInfo, MediaError> {
    let input_canon = input.canonicalize().map_err(MediaError::disk)?;
    canonical_output_check(&input_canon, output)?;
    let source = File::open(input_canon).map_err(MediaError::disk)?;
    let (flac, prefix, info, metadata) = FlacReader::open(source, true, false, work)?;
    let block_size = if info.sample_rate <= 48_000 {
        4096usize
    } else {
        8192usize
    };
    let out_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(output)
        .map_err(MediaError::disk)?;
    let mut writer = BufWriter::with_capacity(READ_BUFFER_BYTES * 2, out_file);
    let audio_offset = write_initial_header(&mut writer, &prefix, &metadata, padding_bytes)?;

    let channels = usize::from(info.channels);
    let shared = Shared::new(channels, block_size);
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(2)
        .clamp(2, 8);
    let bits = u32::from(info.bits_per_sample);
    let sr = info.sample_rate;

    let (decode_res, write_res) = std::thread::scope(|scope| {
        let dec = scope.spawn(|| {
            let mut guard = PanicGuard {
                shared: &shared,
                armed: true,
            };
            let res = run_decoder(flac, info, block_size, &shared, work);
            guard.armed = false;
            if let Err(ref err) = res {
                shared.fail(err.clone());
            }
            res
        });
        for _ in 0..workers {
            scope.spawn(|| run_worker(&shared, bits, sr));
        }
        let wres = write_ordered_frames(&shared, &mut writer, work);
        if let Err(ref err) = wres {
            shared.fail(err.clone());
        }
        (
            dec.join()
                .unwrap_or_else(|_| Err(invalid(false, "Decoder panicked."))),
            wres,
        )
    });

    let (total_samples, md5) = decode_res?;
    let (min_frame, max_frame) = write_res?;
    finalize_streaminfo(
        writer,
        info,
        block_size as u16,
        min_frame,
        max_frame,
        total_samples,
        md5,
    )?;
    work.check()?;
    Ok(EncodedFlacInfo {
        sample_rate: info.sample_rate,
        channels: info.channels,
        bit_depth: info.bits_per_sample,
        samples: total_samples,
        checksum: md5,
        audio_offset,
    })
}
