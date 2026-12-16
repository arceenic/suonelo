use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::assets::ArtworkResolution;
use crate::qobuz::QobuzError;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaError {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    pub path: Option<PathBuf>,
}

impl MediaError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code,
            message: message.into(),
            retryable,
            path: None,
        }
    }

    pub(crate) fn cancelled() -> Self {
        Self::new("cancelled", "Work was cancelled.", true)
    }

    pub(super) fn disk(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::StorageFull
            || cfg!(windows) && matches!(error.raw_os_error(), Some(39 | 112))
        {
            return Self::new(
                "disk_full",
                "The output drive is full. Free disk space and retry.",
                true,
            );
        }
        let message = match error.kind() {
            std::io::ErrorKind::NotFound => {
                "The output location is missing. Choose a working destination and retry."
            }
            std::io::ErrorKind::PermissionDenied => {
                "The output location denied access. Check its permissions and retry."
            }
            _ => "A file could not be written or read in the output location.",
        };
        Self::new("disk", message, true)
    }

    pub(super) fn at_path(mut self, path: &Path) -> Self {
        if self.path.is_none() {
            self.path = Some(path.to_owned());
        }
        self
    }
}

impl From<QobuzError> for MediaError {
    fn from(error: QobuzError) -> Self {
        Self::new(error.code, error.message, error.retryable)
    }
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MediaError {}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LyricsMode {
    Off,
    Embed,
    #[default]
    External,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OutputOptions {
    pub quality: u8,
    pub folder_template: String,
    pub filename_template: String,
    pub lyrics_mode: LyricsMode,
    pub artwork: ArtworkResolution,
    pub tags: BTreeMap<String, bool>,
    pub limited_to_album_releases: bool,
    pub allow_fallback: bool,
    pub booklet_only: bool,
    pub create_playlist: bool,
    pub smart_discography: bool,
    pub download_cover_art: bool,
    pub embed_cover_art: bool,
    pub cover_filename: String,
    pub safe_mode: bool,
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            quality: 4,
            folder_template: "%album artist%/[(%year%)] %album name% [[Q%target quality%]][[%bit depth%-Bit %sampling rate%kHz]]".into(),
            filename_template: "%track number%. %artist% - %track title%".into(),
            lyrics_mode: LyricsMode::default(),
            artwork: ArtworkResolution::Original,
            tags: BTreeMap::new(),
            limited_to_album_releases: false,
            allow_fallback: true,
            booklet_only: false,
            create_playlist: false,
            smart_discography: true,
            download_cover_art: true,
            embed_cover_art: true,
            cover_filename: "cover".into(),
            safe_mode: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    Mp3,
    Flac,
}

impl AudioFormat {
    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeliveredQuality {
    pub tier: u8,
    pub format: AudioFormat,
    pub bit_depth: Option<u32>,
    /// Sample rate in kHz.
    pub sample_rate: Option<f64>,
}

impl DeliveredQuality {
    pub fn requested(tier: u8) -> Self {
        let (format, bit_depth, sample_rate) = match tier {
            1 => (AudioFormat::Mp3, None, Some(44.1)),
            2 => (AudioFormat::Flac, Some(16), Some(44.1)),
            3 => (AudioFormat::Flac, Some(24), Some(96.0)),
            _ => (AudioFormat::Flac, Some(24), Some(192.0)),
        };
        Self {
            tier,
            format,
            bit_depth,
            sample_rate,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseLayout {
    pub album_root: PathBuf,
    pub disc_dirs: BTreeMap<u32, PathBuf>,
    pub cover_dir: Option<PathBuf>,
}

impl ReleaseLayout {
    pub fn disc_dir(&self, disc: u32) -> &Path {
        self.disc_dirs
            .get(&disc)
            .map_or(self.album_root.as_path(), PathBuf::as_path)
    }
}

#[derive(Clone, Copy)]
pub struct TransferProgress {
    pub attempt: u64,
    pub phase: TransferPhase,
    pub received: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferPhase {
    Connecting,
    Transferring,
    Processing,
}
