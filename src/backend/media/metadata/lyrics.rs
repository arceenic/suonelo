use std::{
    fs::{self, File},
    io::{BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use lofty::{
    TextEncoding,
    config::ParseOptions,
    file::AudioFile,
    flac::FlacFile,
    id3::v2::{Frame, Id3v2Tag, UnsynchronizedTextFrame},
    mpeg::MpegFile,
};

use super::super::{AudioFormat, MediaError, codec};
use super::tag_io::{
    LOFTY_READ_BUFFER_BYTES, file_in_use, is_sharing_violation, map_io_error, map_lofty_error,
    save_audio_tags,
};
use crate::platform::paths::is_reparse_or_symlink;

const MAX_LYRICS_BYTES: u64 = 1024 * 1024;

fn unsafe_path(path: &Path, what: &str) -> MediaError {
    MediaError::new(
        "lyrics_unsafe",
        format!("The {what} cannot be read because it is a symbolic link or not a regular file."),
        false,
    )
    .at_path(path)
}

fn detect_format(path: &Path) -> Result<AudioFormat, MediaError> {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("flac") => Ok(AudioFormat::Flac),
        Some("mp3") => Ok(AudioFormat::Mp3),
        _ => Err(MediaError::new(
            "audio_format",
            "Only FLAC and MP3 audio files support embedded lyrics.",
            false,
        )
        .at_path(path)),
    }
}

fn read_sidecar_text(path: &Path) -> Result<Option<String>, MediaError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(MediaError::disk(error).at_path(path)),
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(unsafe_path(path, "lyrics file"));
    }
    if meta.len() > MAX_LYRICS_BYTES {
        return Err(MediaError::new(
            "lyrics_too_large",
            "The lyrics file exceeds the 1 MiB size limit.",
            false,
        )
        .at_path(path));
    }
    let file = File::open(path).map_err(|error| MediaError::disk(error).at_path(path))?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_LYRICS_BYTES) as usize);
    file.take(MAX_LYRICS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| MediaError::disk(error).at_path(path))?;
    if bytes.len() as u64 > MAX_LYRICS_BYTES {
        return Err(MediaError::new(
            "lyrics_too_large",
            "The lyrics file exceeds the 1 MiB size limit.",
            false,
        )
        .at_path(path));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        MediaError::new(
            "lyrics_encoding",
            "The lyrics file is not valid UTF-8.",
            false,
        )
        .at_path(path)
    })?;
    Ok((!text.trim().is_empty()).then_some(text))
}

fn read_embedded_text(audio_path: &Path) -> Result<Option<String>, MediaError> {
    const READ_MSG: &str = "Could not read embedded lyrics from the audio file.";
    let meta = fs::symlink_metadata(audio_path)
        .map_err(|error| MediaError::disk(error).at_path(audio_path))?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(unsafe_path(audio_path, "audio file"));
    }
    let format = detect_format(audio_path)?;
    let file = File::open(audio_path)
        .map_err(|error| map_io_error(error, audio_path, "disk", READ_MSG))?;
    let mut reader = BufReader::with_capacity(LOFTY_READ_BUFFER_BYTES, file);
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);
    let text = match format {
        AudioFormat::Flac => {
            let flac = FlacFile::read_from(&mut reader, options)
                .map_err(|err| map_lofty_error(&err, audio_path, "tags", READ_MSG))?;
            flac.vorbis_comments().and_then(|comments| {
                comments
                    .get("LYRICS")
                    .or_else(|| comments.get("UNSYNCEDLYRICS"))
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
            })
        }
        AudioFormat::Mp3 => {
            let mpeg = MpegFile::read_from(&mut reader, options)
                .map_err(|err| map_lofty_error(&err, audio_path, "tags", READ_MSG))?;
            mpeg.id3v2().and_then(extract_id3_uslt)
        }
    };
    Ok(text)
}

fn extract_id3_uslt(tag: &Id3v2Tag) -> Option<String> {
    let mut fallback = None;
    for frame in tag {
        if let Frame::UnsynchronizedText(uslt) = frame
            && !uslt.content.trim().is_empty()
        {
            if uslt.description == "suonelo lyrics" {
                return Some(uslt.content.as_ref().to_owned());
            }
            if fallback.is_none() {
                fallback = Some(uslt.content.as_ref().to_owned());
            }
        }
    }
    fallback
}

pub fn read_local_lyrics(
    audio_path: &Path,
    sidecar_path: Option<&Path>,
) -> Result<Option<(String, bool)>, MediaError> {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(3);
    if let Some(sidecar) = sidecar_path.filter(|path| *path != audio_path) {
        candidates.push(sidecar.to_owned());
    }
    for ext in ["lrc", "txt"] {
        let candidate = audio_path.with_extension(ext);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    for path in candidates {
        if let Some(text) = read_sidecar_text(&path)? {
            let (timed, _) = crate::qobuz::parse_lrc(&text);
            return Ok(Some((text, timed)));
        }
    }
    Ok(read_embedded_text(audio_path)?.map(|text| {
        let (timed, _) = crate::qobuz::parse_lrc(&text);
        (text, timed)
    }))
}

pub(super) fn read_flac_streaminfo_payload(path: &Path) -> Result<[u8; 34], MediaError> {
    let mut file = File::open(path).map_err(|error| MediaError::disk(error).at_path(path))?;
    let mut header = [0_u8; 42];
    file.read_exact(&mut header).map_err(|_| {
        MediaError::new(
            "flac_verification",
            "The FLAC STREAMINFO block is missing or invalid.",
            true,
        )
        .at_path(path)
    })?;
    if &header[..4] != b"fLaC" || header[4] & 0x7f != 0 || header[5..8] != [0, 0, 34] {
        return Err(MediaError::new(
            "flac_verification",
            "The FLAC STREAMINFO block is missing or invalid.",
            true,
        )
        .at_path(path));
    }
    Ok(header[8..42]
        .try_into()
        .expect("34-byte STREAMINFO payload"))
}

fn write_lyrics_tag(path: &Path, format: AudioFormat, lyrics_text: &str) -> Result<(), MediaError> {
    const TAG_MSG: &str = "Could not write embedded lyrics to the audio file.";
    let file = File::open(path).map_err(|error| map_io_error(error, path, "disk", TAG_MSG))?;
    let mut reader = BufReader::with_capacity(LOFTY_READ_BUFFER_BYTES, file);
    match format {
        AudioFormat::Flac => {
            let mut audio = FlacFile::read_from(&mut reader, ParseOptions::new())
                .map_err(|err| map_lofty_error(&err, path, "tags", TAG_MSG))?;
            drop(reader);
            if audio.vorbis_comments().is_none() {
                audio.set_vorbis_comments(Default::default());
            }
            let tag = audio
                .vorbis_comments_mut()
                .ok_or_else(|| MediaError::new("tags", TAG_MSG, true).at_path(path))?;
            tag.insert("LYRICS".into(), lyrics_text.to_owned());
            save_audio_tags(
                path,
                AudioFormat::Flac,
                &audio,
                audio.id3v2().is_none(),
                TAG_MSG,
            )
        }
        AudioFormat::Mp3 => {
            let mut audio = MpegFile::read_from(&mut reader, ParseOptions::new())
                .map_err(|err| map_lofty_error(&err, path, "tags", TAG_MSG))?;
            drop(reader);
            if audio.id3v2().is_none() {
                audio.set_id3v2(Id3v2Tag::new());
            }
            let tag = audio
                .id3v2_mut()
                .ok_or_else(|| MediaError::new("tags", TAG_MSG, true).at_path(path))?;
            tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
                TextEncoding::UTF8,
                *b"und",
                "suonelo lyrics",
                lyrics_text.to_owned(),
            )));
            let stream_safe = audio.id3v1().is_none() && audio.ape().is_none();
            save_audio_tags(path, AudioFormat::Mp3, &audio, stream_safe, TAG_MSG)
        }
    }
}

pub fn embed_lyrics_in_place(audio_path: &Path, lyrics_text: &str) -> Result<(), MediaError> {
    let meta = fs::symlink_metadata(audio_path).map_err(|error| {
        if is_sharing_violation(&error) {
            file_in_use(audio_path)
        } else {
            MediaError::disk(error).at_path(audio_path)
        }
    })?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(unsafe_path(audio_path, "audio file"));
    }
    let format = detect_format(audio_path)?;
    let parent = audio_path.parent().ok_or_else(|| {
        MediaError::new(
            "audio_format",
            "The audio file path has no parent directory.",
            false,
        )
        .at_path(audio_path)
    })?;
    let suffix = format!(
        ".{}",
        match format {
            AudioFormat::Flac => "flac",
            AudioFormat::Mp3 => "mp3",
        }
    );
    let mut temp = tempfile::Builder::new()
        .prefix(".suonelo-lyrics-")
        .suffix(&suffix)
        .tempfile_in(parent)
        .map_err(|error| MediaError::disk(error).at_path(parent))?;

    {
        let mut source = File::open(audio_path).map_err(|error| {
            if is_sharing_violation(&error) {
                file_in_use(audio_path)
            } else {
                MediaError::disk(error).at_path(audio_path)
            }
        })?;
        std::io::copy(&mut source, temp.as_file_mut())
            .map_err(|error| MediaError::disk(error).at_path(audio_path))?;
        temp.as_file_mut()
            .flush()
            .map_err(|error| MediaError::disk(error).at_path(temp.path()))?;
    }
    let temp_path = temp.into_temp_path();

    let original_streaminfo = if format == AudioFormat::Flac {
        Some(read_flac_streaminfo_payload(&temp_path)?)
    } else {
        None
    };

    write_lyrics_tag(&temp_path, format, lyrics_text)?;

    if let Some(expected_streaminfo) = original_streaminfo {
        let updated_streaminfo = read_flac_streaminfo_payload(&temp_path)?;
        if updated_streaminfo != expected_streaminfo {
            return Err(MediaError::new(
                "flac_verification",
                "The finalized FLAC did not retain its PCM checksum and properties after tagging.",
                true,
            )
            .at_path(audio_path));
        }
        codec::verify_sync(&temp_path)?;
    }

    fs::OpenOptions::new()
        .write(true)
        .open(&temp_path)
        .and_then(|file| file.sync_all())
        .map_err(|error| MediaError::disk(error).at_path(&temp_path))?;

    temp_path.persist(audio_path).map_err(|error| {
        if is_sharing_violation(&error.error) {
            file_in_use(audio_path)
        } else {
            MediaError::disk(error.error).at_path(audio_path)
        }
    })?;
    Ok(())
}
