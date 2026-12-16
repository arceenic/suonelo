mod catalog;
mod lyrics;
mod tag_io;

pub(super) use catalog::{artists, catalog_track, genres, text_at};
pub use lyrics::{embed_lyrics_in_place, read_local_lyrics};

use std::{borrow::Cow, collections::BTreeMap, fs::File, io::BufReader, path::Path};

use lofty::{
    TextEncoding,
    config::ParseOptions,
    file::AudioFile,
    flac::FlacFile,
    id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame, UnsynchronizedTextFrame},
    mpeg::MpegFile,
    ogg::OggPictureStorage,
    picture::{Picture, PictureType},
};
use serde::Serialize;

use super::{AudioFormat, MediaError, OutputOptions};
use crate::qobuz::{Lyrics, ResolvedTrack};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataField {
    pub id: String,
    pub label: String,
    pub default_enabled: bool,
    pub eligible: bool,
    pub description: String,
    pub value_type: &'static str,
    pub source: &'static str,
    pub available: Option<bool>,
    pub group: Option<&'static str>,
    pub raw_path: Option<String>,
    pub export_tag: Option<String>,
}

struct Field {
    id: &'static str,
    label: &'static str,
    vorbis: &'static str,
    id3: Option<&'static str>,
    enabled: bool,
}

impl Field {
    const fn new(
        id: &'static str,
        label: &'static str,
        vorbis: &'static str,
        id3: Option<&'static str>,
        enabled: bool,
    ) -> Self {
        Self {
            id,
            label,
            vorbis,
            id3,
            enabled,
        }
    }
}

const STANDARD: &[Field] = &[
    Field::new("title", "Title", "TITLE", Some("TIT2"), true),
    Field::new("artist", "Artist", "ARTIST", Some("TPE1"), true),
    Field::new(
        "albumArtist",
        "Album artist",
        "ALBUMARTIST",
        Some("TPE2"),
        true,
    ),
    Field::new("album", "Album", "ALBUM", Some("TALB"), true),
    Field::new("description", "Description", "DESCRIPTION", None, true),
    Field::new(
        "trackNumber",
        "Track number",
        "TRACKNUMBER",
        Some("TRCK"),
        true,
    ),
    Field::new(
        "trackTotal",
        "Track total",
        "TRACKTOTAL",
        Some("TRCK"),
        true,
    ),
    Field::new(
        "discNumber",
        "Disc number",
        "DISCNUMBER",
        Some("TPOS"),
        true,
    ),
    Field::new("discTotal", "Disc total", "DISCTOTAL", Some("TPOS"), true),
    Field::new("releaseDate", "Release date", "DATE", Some("TDRC"), true),
    Field::new("genre", "Genre", "GENRE", Some("TCON"), true),
    Field::new("label", "Label", "LABEL", Some("TPUB"), true),
    Field::new("isrc", "ISRC", "ISRC", Some("TSRC"), true),
    Field::new("barcode", "Barcode", "BARCODE", None, true),
    Field::new("copyright", "Copyright", "COPYRIGHT", Some("TCOP"), true),
    Field::new("composer", "Composer", "COMPOSER", Some("TCOM"), true),
    Field::new("producer", "Producer", "PRODUCER", None, true),
    Field::new("credits", "Credits", "CREDITS", None, true),
    Field::new(
        "replaygain",
        "ReplayGain",
        "REPLAYGAIN_TRACK_GAIN / REPLAYGAIN_TRACK_PEAK",
        None,
        false,
    ),
    Field::new(
        "qobuzAlbumId",
        "Qobuz album ID",
        "QOBUZ_ALBUM_ID",
        None,
        true,
    ),
    Field::new(
        "qobuzTrackId",
        "Qobuz track ID",
        "QOBUZ_TRACK_ID",
        None,
        true,
    ),
    Field::new("releaseType", "Release type", "RELEASETYPE", None, false),
];

pub(super) fn is_default_enabled(id: &str) -> bool {
    STANDARD.iter().any(|field| field.id == id && field.enabled)
}

pub(super) fn metadata_catalog() -> Vec<MetadataField> {
    STANDARD
        .iter()
        .map(|field| MetadataField {
            id: field.id.into(),
            label: field.label.into(),
            default_enabled: field.enabled,
            eligible: true,
            description: format!(
                "FLAC {} · ID3 {}",
                field.vorbis,
                field
                    .id3
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("TXXX {}", field.vorbis))
            ),
            value_type: match field.id {
                "artist" | "genre" | "composer" | "producer" => "list",
                "trackNumber" | "trackTotal" | "discNumber" | "discTotal" => "number",
                _ => "text",
            },
            source: "Qobuz metadata",
            available: None,
            group: None,
            raw_path: None,
            export_tag: None,
        })
        .collect()
}

fn enabled(options: &OutputOptions, field: &Field) -> bool {
    options.tags.get(field.id).copied().unwrap_or(field.enabled)
}

fn set_id3_text(tag: &mut Id3v2Tag, id: &'static str, value: String) {
    tag.insert(Frame::Text(TextInformationFrame::new(
        FrameId::Valid(Cow::Borrowed(id)),
        TextEncoding::UTF8,
        value,
    )));
}

fn set_id3_position(
    tag: &mut Id3v2Tag,
    id: &'static str,
    number: Option<&str>,
    total: Option<&str>,
) {
    if number.is_none() && total.is_none() {
        return;
    }
    let source = tag
        .get_text(&FrameId::Valid(Cow::Borrowed(id)))
        .unwrap_or_default();
    let (source_number, source_total) = source.split_once('/').unwrap_or((source, ""));
    let (number, total) = (
        number.unwrap_or(source_number),
        total.unwrap_or(source_total),
    );
    let value = if total.is_empty() {
        number.to_owned()
    } else {
        format!("{number}/{total}")
    };
    set_id3_text(tag, id, value);
}

fn load_picture(cover: &Path, format: AudioFormat) -> Result<Picture, MediaError> {
    let source = File::open(cover).map_err(|err| {
        tag_io::map_io_error(
            err,
            cover,
            "artwork_embed",
            "The cover was saved beside the audio but could not be embedded.",
        )
    })?;
    let mut reader = BufReader::with_capacity(tag_io::LOFTY_READ_BUFFER_BYTES, source);
    let mut picture = Picture::from_reader(&mut reader).map_err(|err| {
        tag_io::map_lofty_error(
            &err,
            cover,
            "artwork_embed",
            "The cover was saved beside the audio but could not be embedded.",
        )
    })?;
    picture.set_pic_type(PictureType::CoverFront);
    if format == AudioFormat::Flac {
        let mime = picture.mime_type().map_or("", |mime| mime.as_str());
        let description = picture.description().unwrap_or("");
        if super::assets::vorbis_picture_block_len(mime, description, picture.data().len())
            > super::assets::MAX_VORBIS_PICTURE_BLOCK
        {
            return Err(MediaError::new(
                "artwork_embed",
                "The cover was saved beside the audio but could not be embedded.",
                true,
            )
            .at_path(cover));
        }
    }
    Ok(picture)
}

fn write_flac_tags(
    path: &Path,
    mut reader: BufReader<File>,
    mut values: BTreeMap<&'static str, Vec<String>>,
    custom: BTreeMap<String, Vec<String>>,
    lyrics: Option<&Lyrics>,
    picture: Option<Picture>,
) -> Result<(), MediaError> {
    const TAG_MSG: &str = "Could not write or preserve the audio metadata.";
    let mut audio = FlacFile::read_from(&mut reader, ParseOptions::new())
        .map_err(|err| tag_io::map_lofty_error(&err, path, "tags", TAG_MSG))?;
    drop(reader);
    if audio.vorbis_comments().is_none() {
        audio.set_vorbis_comments(Default::default());
    }
    let tag = audio
        .vorbis_comments_mut()
        .ok_or_else(|| MediaError::new("tags", TAG_MSG, true).at_path(path))?;
    let mut set = |key: String, vals: Vec<String>| {
        let mut vals = vals.into_iter();
        if let Some(first) = vals.next() {
            tag.insert(key.clone(), first);
            for value in vals {
                tag.push(key.clone(), value);
            }
        }
    };
    for field in STANDARD {
        if let Some(vals) = values.remove(field.id) {
            set(field.vorbis.to_owned(), vals);
        }
    }
    for (key, vals) in custom {
        set(key, vals);
    }
    if let Some(lyrics) = lyrics {
        set("LYRICS".into(), vec![lyrics.text.clone()]);
    }
    if let Some(picture) = picture {
        audio.remove_picture_type(PictureType::CoverFront);
        audio
            .insert_picture(picture, None)
            .map_err(|err| tag_io::map_lofty_error(&err, path, "tags", TAG_MSG))?;
    }
    tag_io::save_audio_tags(
        path,
        AudioFormat::Flac,
        &audio,
        audio.id3v2().is_none(),
        TAG_MSG,
    )
}

fn write_mp3_tags(
    path: &Path,
    mut reader: BufReader<File>,
    mut values: BTreeMap<&'static str, Vec<String>>,
    custom: BTreeMap<String, Vec<String>>,
    lyrics: Option<&Lyrics>,
    picture: Option<Picture>,
) -> Result<(), MediaError> {
    const TAG_MSG: &str = "Could not write or preserve the audio metadata.";
    let mut audio = MpegFile::read_from(&mut reader, ParseOptions::new())
        .map_err(|err| tag_io::map_lofty_error(&err, path, "tags", TAG_MSG))?;
    drop(reader);
    if audio.id3v2().is_none() {
        audio.set_id3v2(Id3v2Tag::new());
    }
    let tag = audio
        .id3v2_mut()
        .ok_or_else(|| MediaError::new("tags", TAG_MSG, true).at_path(path))?;
    let text = |key| {
        values
            .get(key)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    };
    set_id3_position(tag, "TRCK", text("trackNumber"), text("trackTotal"));
    set_id3_position(tag, "TPOS", text("discNumber"), text("discTotal"));
    for field in STANDARD {
        let Some(vals) = values.remove(field.id) else {
            continue;
        };
        match field.id3 {
            Some("TRCK" | "TPOS") => {}
            Some(id) => set_id3_text(tag, id, vals.join("\0")),
            None => {
                tag.insert_user_text(field.vorbis.to_owned(), vals.join("\0"));
            }
        }
    }
    for (key, vals) in custom {
        tag.insert_user_text(key, vals.join("\0"));
    }
    if let Some(lyrics) = lyrics {
        // The LRC timestamps remain in the text for players which recognize embedded LRC.
        tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"und",
            "suonelo lyrics",
            lyrics.text.clone(),
        )));
    }
    if let Some(picture) = picture {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.insert_picture(picture);
    }
    let stream_safe = audio.id3v1().is_none() && audio.ape().is_none();
    tag_io::save_audio_tags(path, AudioFormat::Mp3, &audio, stream_safe, TAG_MSG)
}

pub(super) fn write_tags(
    path: &Path,
    format: AudioFormat,
    track: &ResolvedTrack,
    options: &OutputOptions,
    lyrics: Option<&Lyrics>,
    cover: Option<&Path>,
) -> Result<(), MediaError> {
    const TAG_MSG: &str = "Could not write or preserve the audio metadata.";
    let source =
        File::open(path).map_err(|err| tag_io::map_io_error(err, path, "tags", TAG_MSG))?;
    let values = catalog::filter_enabled_standard(track, options);
    let custom = catalog::custom_tags(track, options);
    if values.is_empty() && custom.is_empty() && lyrics.is_none() && cover.is_none() {
        return Ok(());
    }
    let picture = cover.map(|cover| load_picture(cover, format)).transpose()?;
    let reader = BufReader::with_capacity(tag_io::LOFTY_READ_BUFFER_BYTES, source);
    match format {
        AudioFormat::Flac => write_flac_tags(path, reader, values, custom, lyrics, picture),
        AudioFormat::Mp3 => write_mp3_tags(path, reader, values, custom, lyrics, picture),
    }
}

#[cfg(test)]
use catalog::{custom_tags, standard_values};

#[cfg(test)]
mod tests;
