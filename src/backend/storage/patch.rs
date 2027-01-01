use super::settings::{Appearance, DefaultHome, MaxConnections, Settings};
use crate::{
    debug_log::DebugLogVerbosity,
    error::{AppError, Result},
    locations::SavedLocation,
    media::{self, ArtworkResolution, LyricsMode},
    storage::DownloadMode,
};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SettingsPatch {
    pub(in crate::storage) quality: Option<u8>,
    pub(in crate::storage) interval_seconds: Option<f64>,
    pub(crate) max_connections: Option<MaxConnections>,
    pub(in crate::storage) download_mode: Option<DownloadMode>,
    pub(in crate::storage) folder_template: Option<String>,
    pub(in crate::storage) filename_template: Option<String>,
    pub(in crate::storage) lyrics_mode: Option<LyricsMode>,
    pub(in crate::storage) artwork: Option<ArtworkResolution>,
    pub(in crate::storage) tags: Option<BTreeMap<String, bool>>,
    pub(in crate::storage) output_path: Option<String>,
    pub(in crate::storage) appearance: Option<Appearance>,
    pub(in crate::storage) theme: Option<String>,
    pub(crate) default_home: Option<DefaultHome>,
    pub(crate) confirm_exit_on_pending: Option<bool>,
    pub(crate) prefetch_explore: Option<bool>,
    pub(crate) debug_logging_enabled: Option<bool>,
    pub(crate) debug_logging_verbosity: Option<DebugLogVerbosity>,
    pub(crate) audio_output_device: Option<String>,
    pub(crate) audio_output_device_name: Option<String>,
    pub(crate) audio_output_device_transport: Option<crate::player::dto::AudioTransportKind>,
    pub(crate) bit_perfect_mode: Option<bool>,
    pub(crate) player_volume: Option<f32>,
    pub(in crate::storage) limited_to_album_releases: Option<bool>,
    pub(in crate::storage) allow_fallback: Option<bool>,
    pub(in crate::storage) booklet_only: Option<bool>,
    pub(in crate::storage) create_playlist: Option<bool>,
    pub(in crate::storage) smart_discography: Option<bool>,
    pub(in crate::storage) download_cover_art: Option<bool>,
    pub(in crate::storage) embed_cover_art: Option<bool>,
    pub(in crate::storage) cover_filename: Option<String>,
    pub(in crate::storage) safe_mode: Option<bool>,
    // Accept retired settings from older clients without interpreting their values.
    #[serde(rename = "flacPath")]
    pub(in crate::storage) _legacy_flac_path: serde::de::IgnoredAny,
    #[serde(rename = "reencodeFlac")]
    pub(in crate::storage) _legacy_reencode_flac: serde::de::IgnoredAny,
}

impl Settings {
    pub fn apply(&self, root: &Path, patch: SettingsPatch) -> Result<Self> {
        let mut next = self.clone();
        apply_output_flags(&mut next, &patch);
        apply_general_and_player_patch(&mut next, &patch)?;
        apply_transfer_patch(
            &mut next,
            patch.safe_mode,
            patch.quality,
            patch.interval_seconds,
            patch.max_connections,
        )?;
        apply_output_templates(
            &mut next,
            patch.download_mode,
            patch.folder_template,
            patch.filename_template,
        )?;
        apply_output_options(&mut next, patch.lyrics_mode, patch.artwork, patch.tags)?;
        if let Some(path) = patch.output_path {
            next.output_location = location(
                root,
                &path,
                Path::is_dir,
                "Choose an existing destination folder.",
            )?;
        }
        if let Some(appearance) = patch.appearance {
            next.appearance = appearance;
        }
        if let Some(theme) = patch.theme {
            next.select_theme(validate_theme(theme)?);
        }
        apply_cover_filename(&mut next, patch.cover_filename.as_deref())?;
        next.revision += 1;
        Ok(next)
    }
}

fn apply_output_templates(
    next: &mut Settings,
    download_mode: Option<DownloadMode>,
    folder_template: Option<String>,
    filename_template: Option<String>,
) -> Result<()> {
    if let Some(mode) = download_mode {
        next.download_mode = mode;
    }
    if let Some(folder) = folder_template {
        next.output.folder_template = folder;
    }
    if let Some(filename) = filename_template {
        next.output.filename_template = filename;
    }
    media::preview_output(
        &next.output.folder_template,
        &next.output.filename_template,
        next.output.quality,
        next.output.safe_mode,
    )
    .map_err(|error| AppError::media(error, "settings"))?;
    Ok(())
}

fn apply_output_options(
    next: &mut Settings,
    lyrics_mode: Option<LyricsMode>,
    artwork: Option<ArtworkResolution>,
    tags: Option<BTreeMap<String, bool>>,
) -> Result<()> {
    if let Some(mode) = lyrics_mode {
        next.output.lyrics_mode = mode;
    }
    if let Some(artwork) = artwork {
        next.output.artwork = artwork;
    }
    if let Some(tags) = tags {
        if tags.len() > 2048 || tags.keys().any(|id| id.len() > 256) {
            return Err(AppError::invalid(
                "settings",
                "The metadata selection is too large.",
            ));
        }
        next.output.tags.extend(tags);
    }
    Ok(())
}

fn apply_output_flags(next: &mut Settings, patch: &SettingsPatch) {
    next.output.limited_to_album_releases = patch
        .limited_to_album_releases
        .unwrap_or(next.output.limited_to_album_releases);
    next.output.allow_fallback = patch.allow_fallback.unwrap_or(next.output.allow_fallback);
    next.output.booklet_only = patch.booklet_only.unwrap_or(next.output.booklet_only);
    next.output.create_playlist = patch.create_playlist.unwrap_or(next.output.create_playlist);
    next.output.smart_discography = patch
        .smart_discography
        .unwrap_or(next.output.smart_discography);
    next.output.download_cover_art = patch
        .download_cover_art
        .unwrap_or(next.output.download_cover_art);
    next.output.embed_cover_art = patch.embed_cover_art.unwrap_or(next.output.embed_cover_art);
}

fn apply_cover_filename(next: &mut Settings, cover_filename: Option<&str>) -> Result<()> {
    let Some(filename) = cover_filename else {
        return Ok(());
    };
    let filename = filename.trim();
    media::validate_cover_filename(filename).map_err(|error| AppError::media(error, "settings"))?;
    next.output.cover_filename = if filename.is_empty() {
        "cover".into()
    } else {
        filename.into()
    };
    Ok(())
}

fn apply_general_and_player_patch(next: &mut Settings, patch: &SettingsPatch) -> Result<()> {
    if let Some(default_home) = patch.default_home {
        next.default_home = default_home;
    }
    if let Some(confirm) = patch.confirm_exit_on_pending {
        next.confirm_exit_on_pending = confirm;
    }
    if let Some(prefetch) = patch.prefetch_explore {
        next.prefetch_explore = prefetch;
    }
    if let Some(debug_enabled) = patch.debug_logging_enabled {
        next.debug_logging_enabled = debug_enabled;
    }
    if let Some(debug_verbosity) = patch.debug_logging_verbosity {
        next.debug_logging_verbosity = debug_verbosity;
    }
    if let Some(device) = patch.audio_output_device.as_deref() {
        let trimmed = device.trim();
        if trimmed.is_empty() {
            next.audio_output_device = None;
            next.audio_output_device_name = None;
            next.audio_output_device_transport = None;
        } else {
            if next.audio_output_device.as_deref() != Some(trimmed) {
                next.audio_output_device_name = None;
                next.audio_output_device_transport = None;
            }
            next.audio_output_device = Some(trimmed.to_owned());
        }
    }
    if let Some(name) = patch.audio_output_device_name.as_deref() {
        let trimmed = name.trim();
        next.audio_output_device_name = if trimmed.is_empty() || next.audio_output_device.is_none()
        {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }
    if let Some(transport) = patch.audio_output_device_transport {
        next.audio_output_device_transport =
            next.audio_output_device.is_some().then_some(transport);
    }
    if let Some(bit_perfect) = patch.bit_perfect_mode {
        next.bit_perfect_mode = bit_perfect;
    }
    if let Some(volume) = patch.player_volume {
        if !volume.is_finite() {
            return Err(AppError::invalid(
                "settings",
                "Enter a valid player volume.",
            ));
        }
        next.player_volume = volume.clamp(0.0, 1.0);
    }
    Ok(())
}

pub(super) fn validate_theme(theme: String) -> Result<String> {
    if [
        "Suonelo",
        "Vercel",
        "Spotify",
        "Material Design",
        "Claymorphism",
        "Violet",
    ]
    .contains(&theme.as_str())
    {
        Ok(theme)
    } else {
        Err(AppError::invalid(
            "settings",
            "Choose a theme from the appearance panel.",
        ))
    }
}

fn location(
    root: &Path,
    text: &str,
    check: impl Fn(&Path) -> bool,
    message: &'static str,
) -> Result<Option<SavedLocation>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let path = Path::new(text.trim());
    if !check(path) {
        return Err(AppError::invalid("settings", message));
    }
    SavedLocation::new(path, root).map(Some)
}

fn apply_transfer_patch(
    next: &mut Settings,
    safe_mode: Option<bool>,
    quality: Option<u8>,
    interval: Option<f64>,
    connections: Option<MaxConnections>,
) -> Result<()> {
    if let Some(safe_mode) = safe_mode {
        next.output.safe_mode = safe_mode;
    }
    if let Some(quality) = quality {
        if !(1..=4).contains(&quality) {
            return Err(AppError::invalid(
                "settings",
                "Choose a quality tier from 1 through 4.",
            ));
        }
        next.output.quality = quality;
    }
    if let Some(interval) = interval {
        if !interval.is_finite() || interval < 0.0 {
            return Err(AppError::invalid(
                "settings",
                "Enter a nonnegative start interval.",
            ));
        }
        next.interval_seconds = interval;
    }
    if let Some(connections) = connections {
        if matches!(connections, MaxConnections::Count(n) if !MaxConnections::valid_count(n)) {
            return Err(AppError::invalid(
                "settings",
                "Choose Auto, 1, 2, 4, 8, 16, 32, or Unlimited.",
            ));
        }
        next.max_connections = connections;
    }
    Ok(())
}
