use base64::{Engine, engine::general_purpose::STANDARD};
use image::ImageFormat;
use lofty::config::ParseOptions;
use lofty::picture::PictureType;
use lofty::prelude::TaggedFileExt as _;
use lofty::probe::Probe;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

const MAX_EMBEDDED_ARTWORK_BYTES: usize = 20 * 1024 * 1024;

pub(super) fn read_embedded_artwork(path: &Path) -> Result<Option<String>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot stat audio file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err("Refusing symlink, reparse point, or non-regular audio file.".into());
    }
    let file = File::open(path).map_err(|e| format!("Cannot open audio file: {e}"))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("Cannot inspect audio file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&fmeta) || !fmeta.is_file() {
        return Err("Audio path changed to non-regular file.".into());
    }
    let tagged = match Probe::new(BufReader::new(file))
        .options(
            ParseOptions::new()
                .read_properties(false)
                .read_cover_art(true),
        )
        .guess_file_type()
    {
        Ok(probe) => match probe.read() {
            Ok(file) => file,
            Err(_) => return Ok(None),
        },
        Err(_) => return Ok(None),
    };

    let mut fallback: Option<&[u8]> = None;
    let primary = tagged.primary_tag();
    let tags = primary.into_iter().chain(
        tagged
            .tags()
            .iter()
            .filter(|t| primary.is_none_or(|p| !std::ptr::eq(*t, p))),
    );

    for tag in tags {
        for pic in tag.pictures() {
            let bytes = pic.data();
            if bytes.is_empty() || bytes.len() > MAX_EMBEDDED_ARTWORK_BYTES {
                continue;
            }
            if pic.pic_type() == PictureType::CoverFront {
                if let Some(uri) = encode_artwork_data_uri(bytes) {
                    return Ok(Some(uri));
                }
            } else if fallback.is_none() {
                fallback = Some(bytes);
            }
        }
    }

    Ok(fallback.and_then(encode_artwork_data_uri))
}

fn encode_artwork_data_uri(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX_EMBEDDED_ARTWORK_BYTES {
        return None;
    }
    let mime = match image::guess_format(bytes).ok()? {
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Png => "image/png",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Gif => "image/gif",
        _ => return None,
    };
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}
