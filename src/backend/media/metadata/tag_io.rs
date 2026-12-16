use std::{
    fs::{File, OpenOptions},
    io::{self, BufWriter, Cursor, ErrorKind, Read, Seek, SeekFrom, Write},
    path::Path,
};

use lofty::{config::WriteOptions, file::AudioFile};

use super::super::{AudioFormat, MediaError};

pub(super) const LOFTY_READ_BUFFER_BYTES: usize = 64 * 1024;
const TAIL_COPY_BUFFER_BYTES: usize = 256 * 1024;
const MAX_RAM_HEADER_BYTES: u64 = 32 * 1024 * 1024;

pub(super) fn is_sharing_violation(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

pub(super) fn is_disk_full(error: &io::Error) -> bool {
    if error.kind() == ErrorKind::StorageFull {
        return true;
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(39 | 112))
    }
    #[cfg(not(windows))]
    {
        matches!(error.raw_os_error(), Some(28 | 122))
    }
}

pub(super) fn file_in_use(path: &Path) -> MediaError {
    MediaError::new(
        "file_in_use",
        "Close or pause playback on this track before embedding lyrics.",
        true,
    )
    .at_path(path)
}

pub(super) fn map_io_error(
    error: io::Error,
    path: &Path,
    fallback_code: &'static str,
    fallback_message: &'static str,
) -> MediaError {
    if is_disk_full(&error) {
        return MediaError::disk(error).at_path(path);
    }
    if is_sharing_violation(&error) {
        return file_in_use(path);
    }
    MediaError::new(fallback_code, fallback_message, true).at_path(path)
}

pub(super) fn map_lofty_error(
    error: &(impl std::error::Error + 'static),
    path: &Path,
    fallback_code: &'static str,
    fallback_message: &'static str,
) -> MediaError {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(io_err) = err.downcast_ref::<io::Error>() {
            if is_disk_full(io_err) {
                return MediaError::new(
                    "disk_full",
                    "Not enough free disk space is available for this download.",
                    false,
                )
                .at_path(path);
            }
            if is_sharing_violation(io_err) {
                return file_in_use(path);
            }
        }
        current = err.source();
    }
    MediaError::new(fallback_code, fallback_message, true).at_path(path)
}

fn synchsafe_u32(bytes: [u8; 4]) -> u64 {
    u64::from(
        ((u32::from(bytes[0]) & 0x7f) << 21)
            | ((u32::from(bytes[1]) & 0x7f) << 14)
            | ((u32::from(bytes[2]) & 0x7f) << 7)
            | (u32::from(bytes[3]) & 0x7f),
    )
}

fn skip_leading_id3v2(file: &mut File, file_len: u64) -> io::Result<u64> {
    let mut pos = 0_u64;
    let mut header = [0_u8; 10];
    while pos + 10 <= file_len {
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut header)?;
        if &header[..3] != b"ID3" {
            break;
        }
        let body = synchsafe_u32([header[6], header[7], header[8], header[9]]);
        let footer = u64::from((header[5] & 0x10 != 0) as u8 * 10);
        let next = pos
            .saturating_add(10)
            .saturating_add(body)
            .saturating_add(footer);
        if next > file_len {
            return Ok(pos);
        }
        pos = next;
    }
    Ok(pos)
}

fn find_flac_metadata_end(file: &mut File, file_len: u64) -> io::Result<Option<u64>> {
    let mut pos = skip_leading_id3v2(file, file_len)?;
    if pos + 4 > file_len {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(pos))?;
    let mut magic = [0_u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"fLaC" {
        return Ok(None);
    }
    pos += 4;
    let mut hdr = [0_u8; 4];
    while pos + 4 <= file_len {
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut hdr)?;
        let last = hdr[0] & 0x80 != 0;
        let block_len = u64::from(u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]));
        pos = pos.saturating_add(4).saturating_add(block_len);
        if pos > file_len {
            return Ok(None);
        }
        if last {
            return Ok(Some(pos));
        }
    }
    Ok(None)
}

fn copy_exact_chunks(
    reader: &mut File,
    writer: &mut impl Write,
    mut remaining: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let read = reader.read(&mut buf[..want])?;
        if read == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "unexpected EOF during audio tail copy",
            ));
        }
        writer.write_all(&buf[..read])?;
        remaining -= read as u64;
    }
    Ok(())
}

pub(super) fn save_audio_tags<A: AudioFile>(
    path: &Path,
    format: AudioFormat,
    audio: &A,
    allow_streaming_tail: bool,
    tag_msg: &'static str,
) -> Result<(), MediaError> {
    if allow_streaming_tail && try_save_streaming_tail(path, format, audio, tag_msg)?.is_some() {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    audio
        .save_to(&mut file, WriteOptions::default())
        .map_err(|err| map_lofty_error(&err, path, "tags", tag_msg))
}

fn try_save_streaming_tail<A: AudioFile>(
    path: &Path,
    format: AudioFormat,
    audio: &A,
    tag_msg: &'static str,
) -> Result<Option<()>, MediaError> {
    let mut source = File::open(path).map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    let file_len = source
        .metadata()
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?
        .len();
    let tail_offset = match format {
        AudioFormat::Flac => find_flac_metadata_end(&mut source, file_len)
            .map_err(|err| map_io_error(err, path, "tags", tag_msg))?,
        AudioFormat::Mp3 => Some(
            skip_leading_id3v2(&mut source, file_len)
                .map_err(|err| map_io_error(err, path, "tags", tag_msg))?,
        ),
    };
    let Some(tail_offset) = tail_offset else {
        return Ok(None);
    };
    let probe_pad = if format == AudioFormat::Mp3 { 8192 } else { 64 };
    let prefix_len = tail_offset.saturating_add(probe_pad).min(file_len);
    if prefix_len > MAX_RAM_HEADER_BYTES {
        return Ok(None);
    }
    let mut mem_buf = vec![0_u8; usize::try_from(prefix_len).unwrap_or(usize::MAX)];
    source
        .seek(SeekFrom::Start(0))
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    source
        .read_exact(&mut mem_buf)
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;

    let suffix_len = usize::try_from(prefix_len - tail_offset).unwrap_or(0);
    let expected_suffix = mem_buf[mem_buf.len() - suffix_len..].to_vec();
    let mut cursor = Cursor::new(mem_buf);
    if audio.save_to(&mut cursor, WriteOptions::default()).is_err() {
        return Ok(None);
    }
    let mem_buf = cursor.into_inner();
    if mem_buf.len() < suffix_len || mem_buf[mem_buf.len() - suffix_len..] != expected_suffix {
        return Ok(None);
    }
    let new_header = &mem_buf[..mem_buf.len() - suffix_len];

    if u64::try_from(new_header.len()).ok() == Some(tail_offset) {
        drop(source);
        write_header_in_place(path, new_header, tag_msg)?;
        return Ok(Some(()));
    }

    rewrite_with_tail_copy(path, source, new_header, tail_offset, file_len, tag_msg)?;
    Ok(Some(()))
}

fn write_header_in_place(
    path: &Path,
    new_header: &[u8],
    tag_msg: &'static str,
) -> Result<(), MediaError> {
    let mut target = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    target
        .seek(SeekFrom::Start(0))
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    target
        .write_all(new_header)
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    target
        .flush()
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    target
        .sync_all()
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))
}

fn rewrite_with_tail_copy(
    path: &Path,
    mut source: File,
    new_header: &[u8],
    tail_offset: u64,
    file_len: u64,
    tag_msg: &'static str,
) -> Result<(), MediaError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = tempfile::Builder::new()
        .prefix(".suonelo-tag-")
        .tempfile_in(parent)
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    let mut copy_buf = vec![0_u8; TAIL_COPY_BUFFER_BYTES];
    {
        let mut writer = BufWriter::with_capacity(TAIL_COPY_BUFFER_BYTES, temp.as_file());
        writer
            .write_all(new_header)
            .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
        source
            .seek(SeekFrom::Start(tail_offset))
            .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
        copy_exact_chunks(
            &mut source,
            &mut writer,
            file_len - tail_offset,
            &mut copy_buf,
        )
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
        writer
            .flush()
            .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    }
    temp.as_file()
        .sync_all()
        .map_err(|err| map_io_error(err, path, "tags", tag_msg))?;
    drop(source);
    temp.persist(path)
        .map_err(|err| map_io_error(err.error, path, "tags", tag_msg))?;
    Ok(())
}
