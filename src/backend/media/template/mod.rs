mod parse;

pub(super) use parse::sanitize;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use super::{DeliveredQuality, MediaError, OutputOptions, ReleaseLayout, metadata};
use crate::qobuz::ResolvedTrack;
use parse::{
    OutputTemplate, Part, has_token, parse_template, render, render_folders,
    render_with_album_identity,
};

fn cover_directory(
    album_root: &Path,
    disc_dirs: &BTreeMap<u32, PathBuf>,
    prefix: &[Vec<Part>],
    values: &BTreeMap<&str, String>,
    safe_mode: bool,
) -> Option<PathBuf> {
    let id = values.get("album id")?;
    let release_specific = prefix.iter().any(|component| {
        let rendered = sanitize(&render(component, values), safe_mode);
        let without_identity = sanitize(
            &render_with_album_identity(component, values, false),
            safe_mode,
        );
        rendered != without_identity
            || (rendered.is_empty()
                && !sanitize(id, safe_mode).is_empty()
                && component
                    .iter()
                    .any(|part| matches!(part, Part::Token(name) if *name == "album name")))
    });
    if release_specific || disc_dirs.is_empty() {
        return Some(album_root.to_owned());
    }
    if disc_dirs.len() == 1 {
        return disc_dirs.values().next().cloned();
    }
    // Use the canonical identity as part of the directory name even if the title
    // needs truncating. An invalid ID cannot safely distinguish two editions.
    if id.is_empty() || sanitize(id, safe_mode) != *id || id.len() > 218 {
        return None;
    }
    let suffix = format!("[{id}]");
    let mut title = values
        .get("album name")
        .map_or_else(String::new, |title| sanitize(title, safe_mode));
    let room = 220usize.saturating_sub(suffix.len() + 1);
    title.truncate(title.floor_char_boundary(room.min(title.len())));
    let title = title.trim_end_matches(['.', ' ']);
    let name = if title.is_empty() {
        suffix
    } else {
        format!("{title} {suffix}")
    };
    Some(album_root.join(name))
}

fn add_quality(values: &mut BTreeMap<&str, String>, tier: u8, quality: &DeliveredQuality) {
    values.insert("target quality", tier.to_string());
    if let Some(depth) = quality.bit_depth {
        values.insert("bit depth", depth.to_string());
    }
    if let Some(rate) = quality.sample_rate {
        values.insert("sampling rate", rate.to_string());
    }
}

pub fn preview_output(
    folder: &str,
    filename: &str,
    quality: u8,
    safe_mode: bool,
) -> Result<PathBuf, MediaError> {
    let template = parse_template(folder, filename)?;
    let quality = DeliveredQuality::requested(quality);
    let mut values = BTreeMap::from([
        ("artist", "Aster Vale".into()),
        ("album artist", "Aster Vale".into()),
        ("track title", "Quiet orbit".into()),
        ("track number", "03".into()),
        ("year", "2026".into()),
        ("album name", "Music for the Moon".into()),
        ("album version", "(Deluxe Edition)".into()),
        ("album id", "x1sample42".into()),
        ("genre", "Electronic".into()),
        ("disc number", "1".into()),
    ]);
    add_quality(&mut values, quality.tier, &quality);
    Ok(render_folders(&template.folders, &values, safe_mode)
        .join(template.filename(&values, &quality, 3, safe_mode)))
}

fn build_track_values<'a>(
    options: &OutputOptions,
    track: &ResolvedTrack,
    quality: &DeliveredQuality,
) -> (BTreeMap<&'a str, String>, u32) {
    let album = &*track.album;
    let mut values = BTreeMap::from([
        ("artist", metadata::artists(track).join(", ")),
        ("album id", track.album_id.clone()),
        ("disc number", track.disc.to_string()),
    ]);
    if let Some(artist) = metadata::text_at(album, "/artist/name") {
        values.insert("album artist", artist.to_owned());
    }
    if let Some(title) = crate::qobuz::format_album_title(album) {
        values.insert("album name", title);
    }
    if let Some(version) = crate::qobuz::album_version(album) {
        values.insert("album version", version);
    }
    if metadata::text_at(&track.track, "/title").is_some() {
        values.insert("track title", track.title.clone());
    }
    if track.number > 0 {
        values.insert("track number", format!("{:02}", track.number));
    }
    if let Some(year) = metadata::text_at(album, "/release_date_original")
        .or_else(|| metadata::text_at(album, "/release_date_download"))
        .and_then(|date| date.get(..4))
        .filter(|year| year.bytes().all(|b| b.is_ascii_digit()))
    {
        values.insert("year", year.to_owned());
    }
    if let Some(genre) = metadata::genres(album).into_iter().next() {
        values.insert("genre", genre);
    }
    add_quality(&mut values, options.quality, quality);
    let total_discs = album
        .get("media_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(u64::from(track.disc))
        .clamp(1, 999) as u32;
    (values, total_discs)
}

fn deduplicate_disc_dirs(disc_dirs: &mut BTreeMap<u32, PathBuf>) {
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(disc_dirs.len());
    let keys: Vec<(u32, String)> = disc_dirs
        .iter()
        .map(|(&disc, path)| {
            let folded = path.to_string_lossy().to_ascii_lowercase();
            *counts.entry(folded.clone()).or_insert(0) += 1;
            (disc, folded)
        })
        .collect();
    for (disc, folded) in keys {
        if counts.get(&folded).copied().unwrap_or(0) > 1 {
            disc_dirs
                .get_mut(&disc)
                .expect("planned disc directory")
                .push(format!("Disc {disc}"));
        }
    }
}

fn plan_layout(
    root: &Path,
    template: &OutputTemplate,
    values: &mut BTreeMap<&str, String>,
    disc: u32,
    total_discs: u32,
    safe_mode: bool,
) -> ReleaseLayout {
    if let Some(index) = template
        .folders
        .iter()
        .position(|part| has_token(part, "disc number"))
    {
        let album_root = root.join(render_folders(
            &template.folders[..index],
            values,
            safe_mode,
        ));
        // Validate the complete template for every disc before any transfers use it.
        let mut disc_dirs = BTreeMap::new();
        for item in 1..=total_discs {
            values.insert("disc number", item.to_string());
            let path = root.join(render_folders(&template.folders, values, safe_mode));
            disc_dirs.insert(item, path);
        }
        // An optional group may omit the disc token together with missing metadata.
        // Restore disc grouping for every affected output before any file is written.
        deduplicate_disc_dirs(&mut disc_dirs);
        values.insert("disc number", disc.to_string());
        let cover_dir = cover_directory(
            &album_root,
            &disc_dirs,
            &template.folders[..index],
            values,
            safe_mode,
        );
        ReleaseLayout {
            album_root,
            disc_dirs,
            cover_dir,
        }
    } else {
        let album_root = root.join(render_folders(&template.folders, values, safe_mode));
        let disc_dirs = if total_discs > 1 {
            (1..=total_discs)
                .map(|item| (item, album_root.join(format!("Disc {item}"))))
                .collect()
        } else {
            BTreeMap::new()
        };
        let cover_dir = cover_directory(
            &album_root,
            &disc_dirs,
            &template.folders,
            values,
            safe_mode,
        );
        ReleaseLayout {
            album_root,
            disc_dirs,
            cover_dir,
        }
    }
}

pub fn plan_output(
    root: &Path,
    options: &OutputOptions,
    track: &ResolvedTrack,
    quality: &DeliveredQuality,
    pinned: Option<&ReleaseLayout>,
    sequence: usize,
) -> Result<(PathBuf, ReleaseLayout), MediaError> {
    let template = parse_template(&options.folder_template, &options.filename_template)?;
    let (mut values, total_discs) = build_track_values(options, track, quality);
    let layout = match pinned {
        Some(layout) => layout.clone(),
        None => plan_layout(
            root,
            &template,
            &mut values,
            track.disc,
            total_discs,
            options.safe_mode,
        ),
    };
    let path = layout.disc_dir(track.disc).join(template.filename(
        &values,
        quality,
        sequence,
        options.safe_mode,
    ));
    Ok((path, layout))
}

#[cfg(test)]
mod tests;
