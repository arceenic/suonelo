use crate::{
    error::{AppError, Result},
    locations::SavedLocation,
    media::{self, ArtworkResolution, LyricsMode, OutputOptions},
    platform::paths::music_folder,
    qobuz::{BookmarkSummary, CanonicalResource, ResourceKey, ResourceKind},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultHome {
    #[default]
    Downloads,
    Explore,
}

fn default_true() -> bool {
    true
}

pub(super) fn default_player_volume() -> f32 {
    0.7
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub revision: u64,
    #[serde(flatten)]
    pub output: OutputOptions,
    pub interval_seconds: f64,
    pub max_connections: MaxConnections,
    pub download_mode: DownloadMode,
    pub output_location: Option<SavedLocation>,
    pub appearance: Appearance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) light_theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dark_theme: Option<String>,
    pub default_home: DefaultHome,
    #[serde(default = "default_true")]
    pub confirm_exit_on_pending: bool,
    #[serde(default)]
    pub prefetch_explore: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_device: Option<String>,
    pub bit_perfect_mode: bool,
    #[serde(default = "default_player_volume")]
    pub player_volume: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: 0,
            output: OutputOptions::default(),
            interval_seconds: 2.0,
            max_connections: MaxConnections::default(),
            download_mode: DownloadMode::default(),
            output_location: None,
            appearance: Appearance::System,
            theme: Some("Suonelo".into()),
            light_theme: None,
            dark_theme: None,
            default_home: DefaultHome::Downloads,
            confirm_exit_on_pending: true,
            prefetch_explore: false,
            audio_output_device: None,
            bit_perfect_mode: false,
            player_volume: default_player_volume(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MaxConnections {
    Mode(ConnectionMode),
    Count(u8),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionMode {
    Auto,
    Unlimited,
}

impl Default for MaxConnections {
    fn default() -> Self {
        Self::Count(1)
    }
}

impl MaxConnections {
    pub fn limit(self) -> usize {
        match self {
            Self::Mode(ConnectionMode::Auto) => 4,
            Self::Mode(ConnectionMode::Unlimited) => usize::MAX,
            Self::Count(count) if Self::valid_count(count) => usize::from(count),
            Self::Count(_) => 1,
        }
    }

    fn valid_count(count: u8) -> bool {
        matches!(count, 1 | 2 | 4 | 8 | 16 | 32)
    }

    pub(super) fn normalize_count(count: &serde_json::Value) -> u8 {
        match count.as_u64() {
            Some(value @ (1 | 2 | 4 | 8 | 16 | 32)) => value as u8,
            Some(6) => 4,
            Some(10 | 12 | 14) => 8,
            Some(18 | 20 | 22 | 24 | 26 | 28 | 30) => 16,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadMode {
    #[default]
    Sequential,
    Concurrent,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    System,
    Light,
    Dark,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsDto {
    revision: u64,
    #[serde(flatten)]
    output: OutputOptions,
    interval_seconds: f64,
    max_connections: MaxConnections,
    download_mode: DownloadMode,
    output_path: String,
    output_missing: bool,
    appearance: Appearance,
    theme: Option<String>,
    light_theme: Option<String>,
    dark_theme: Option<String>,
    default_home: DefaultHome,
    confirm_exit_on_pending: bool,
    prefetch_explore: bool,
    audio_output_device: Option<String>,
    bit_perfect_mode: bool,
    player_volume: f32,
}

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
    pub(crate) audio_output_device: Option<String>,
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
    pub fn dto(&self, root: &Path) -> SettingsDto {
        let output = self.destination(root);
        SettingsDto {
            revision: self.revision,
            output: self.output.clone(),
            interval_seconds: self.interval_seconds,
            max_connections: self.max_connections,
            download_mode: self.download_mode,
            output_path: output
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            output_missing: !output.as_ref().is_some_and(|p| p.is_dir()),
            appearance: self.appearance,
            theme: self.theme.clone(),
            light_theme: self.light_theme.clone(),
            dark_theme: self.dark_theme.clone(),
            default_home: self.default_home,
            confirm_exit_on_pending: self.confirm_exit_on_pending,
            prefetch_explore: self.prefetch_explore,
            audio_output_device: self.audio_output_device.clone(),
            bit_perfect_mode: self.bit_perfect_mode,
            player_volume: self.player_volume,
        }
    }

    fn select_theme(&mut self, theme: String) {
        self.theme = Some(theme);
        self.light_theme = None;
        self.dark_theme = None;
    }

    pub fn migrated_theme(
        &self,
        expected_revision: u64,
        legacy_dark: bool,
    ) -> Result<Option<Self>> {
        if self.theme.is_some() {
            return Ok(None);
        }
        if self.revision != expected_revision {
            return Err(AppError::new(
                "settings_conflict",
                "settings",
                "Settings changed. Reload and apply the edit again.",
                true,
            ));
        }
        let legacy = if legacy_dark {
            &self.dark_theme
        } else {
            &self.light_theme
        };
        let mut next = self.clone();
        next.select_theme(legacy.clone().unwrap_or_else(|| "Suonelo".into()));
        next.revision = next
            .revision
            .checked_add(1)
            .ok_or_else(|| AppError::invalid("settings", "Settings revision overflow."))?;
        Ok(Some(next))
    }

    pub fn destination(&self, root: &Path) -> Option<PathBuf> {
        self.output_location
            .as_ref()
            .map(|location| location.resolve(root))
            .or_else(music_folder)
    }

    pub fn apply(&self, root: &Path, patch: SettingsPatch) -> Result<Self> {
        let mut next = self.clone();
        apply_transfer_patch(
            &mut next,
            patch.safe_mode,
            patch.quality,
            patch.interval_seconds,
            patch.max_connections,
        )?;
        if let Some(mode) = patch.download_mode {
            next.download_mode = mode;
        }
        if let Some(folder) = patch.folder_template {
            next.output.folder_template = folder;
        }
        if let Some(filename) = patch.filename_template {
            next.output.filename_template = filename;
        }
        media::preview_output(
            &next.output.folder_template,
            &next.output.filename_template,
            next.output.quality,
            next.output.safe_mode,
        )
        .map_err(|error| AppError::media(error, "settings"))?;
        if let Some(mode) = patch.lyrics_mode {
            next.output.lyrics_mode = mode;
        }
        if let Some(artwork) = patch.artwork {
            next.output.artwork = artwork;
        }
        if let Some(tags) = patch.tags {
            if tags.len() > 2048 || tags.keys().any(|id| id.len() > 256) {
                return Err(AppError::invalid(
                    "settings",
                    "The metadata selection is too large.",
                ));
            }
            next.output.tags.extend(tags);
        }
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
        apply_general_and_player_patch(
            &mut next,
            patch.default_home,
            patch.confirm_exit_on_pending,
            patch.prefetch_explore,
            patch.audio_output_device,
            patch.bit_perfect_mode,
            patch.player_volume,
        )?;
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
        if let Some(filename) = patch.cover_filename {
            let filename = filename.trim();
            media::validate_cover_filename(filename)
                .map_err(|error| AppError::media(error, "settings"))?;
            next.output.cover_filename = if filename.is_empty() {
                "cover".into()
            } else {
                filename.into()
            };
        }
        next.revision += 1;
        Ok(next)
    }
}

fn apply_general_and_player_patch(
    next: &mut Settings,
    default_home: Option<DefaultHome>,
    confirm_exit_on_pending: Option<bool>,
    prefetch_explore: Option<bool>,
    audio_output_device: Option<String>,
    bit_perfect_mode: Option<bool>,
    player_volume: Option<f32>,
) -> Result<()> {
    if let Some(default_home) = default_home {
        next.default_home = default_home;
    }
    if let Some(confirm) = confirm_exit_on_pending {
        next.confirm_exit_on_pending = confirm;
    }
    if let Some(prefetch) = prefetch_explore {
        next.prefetch_explore = prefetch;
    }
    if let Some(device) = audio_output_device {
        let trimmed = device.trim();
        next.audio_output_device = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }
    if let Some(bit_perfect) = bit_perfect_mode {
        next.bit_perfect_mode = bit_perfect;
    }
    if let Some(volume) = player_volume {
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkDto {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub album_artist: Option<String>,
    pub album_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    pub bit_depth: Option<u32>,
    pub sampling_rate: Option<f64>,
    pub reason: Option<String>,
    pub thumbnail: Option<Arc<str>>,
    pub resource_kind: Option<ResourceKind>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Bookmark {
    pub key: ResourceKey,
    pub dto: BookmarkDto,
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
}

impl Bookmark {
    pub fn new(id: u64, link: CanonicalResource, reason: String) -> Self {
        let resource_kind = Some(link.key.kind);
        Self {
            key: link.key,
            dto: BookmarkDto {
                id,
                title: link.original_url.clone(),
                url: link.original_url,
                album_artist: None,
                album_name: None,
                edition: None,
                bit_depth: None,
                sampling_rate: None,
                reason: Some(reason),
                thumbnail: None,
                resource_kind,
            },
            fingerprint: None,
            release_id: None,
        }
    }

    pub fn update(&mut self, summary: BookmarkSummary, fingerprint: String) {
        if let Some(activity) = &summary.activity
            && self.key.kind == ResourceKind::Track
        {
            self.release_id = Some(activity.release.clone());
        }
        self.dto.title = summary.title;
        self.dto.album_artist = summary.album_artist;
        self.dto.album_name = summary.album_name;
        self.dto.edition = summary.edition;
        self.dto.bit_depth = summary.bit_depth;
        self.dto.sampling_rate = summary.sample_rate;
        self.dto.thumbnail = summary.thumbnail;
        self.dto.reason = None;
        self.fingerprint = Some(fingerprint);
    }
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
