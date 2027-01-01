use crate::{
    debug_log::DebugLogVerbosity,
    error::{AppError, Result},
    locations::SavedLocation,
    media::OutputOptions,
    platform::paths::music_folder,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    #[serde(default)]
    pub debug_logging_enabled: bool,
    #[serde(default)]
    pub debug_logging_verbosity: DebugLogVerbosity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_output_device_transport: Option<crate::player::dto::AudioTransportKind>,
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
            debug_logging_enabled: false,
            debug_logging_verbosity: DebugLogVerbosity::Minimal,
            audio_output_device: None,
            audio_output_device_name: None,
            audio_output_device_transport: None,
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

    pub(super) fn valid_count(count: u8) -> bool {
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
    debug_logging_enabled: bool,
    debug_logging_verbosity: DebugLogVerbosity,
    audio_output_device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_output_device_name: Option<String>,
    bit_perfect_mode: bool,
    player_volume: f32,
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
            debug_logging_enabled: self.debug_logging_enabled,
            debug_logging_verbosity: self.debug_logging_verbosity,
            audio_output_device: self.audio_output_device.clone(),
            audio_output_device_name: self.audio_output_device_name.clone(),
            bit_perfect_mode: self.bit_perfect_mode,
            player_volume: self.player_volume,
        }
    }

    pub(super) fn select_theme(&mut self, theme: String) {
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
}
