use crate::error::AppError;
use std::fmt;

/// Typed internal error for audio player transport, decoding, and output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlayerError {
    DevicesFailed(String),
    Unavailable(&'static str),
    Suspended,
    Superseded,
    Invalid(&'static str),
    ArtworkFailed(String),
    Output(String),
}

impl PlayerError {
    pub fn into_app_error(self) -> AppError {
        match self {
            Self::DevicesFailed(msg) => AppError::new("player_devices_failed", "player", msg, true),
            Self::Unavailable(msg) => AppError::new("player_unavailable", "player", msg, false),
            Self::Suspended => AppError::new(
                "application_suspended",
                "player",
                "Playback is paused while the computer sleeps.",
                true,
            ),
            Self::Superseded => AppError::new(
                "player_superseded",
                "player",
                "A newer playback command superseded this operation.",
                false,
            ),
            Self::Invalid(msg) => AppError::invalid("player", msg),
            Self::ArtworkFailed(msg) => {
                AppError::new("player_artwork_failed", "player", msg, false)
            }
            Self::Output(msg) => AppError::new("player_failed", "player", msg, false),
        }
    }
}

impl fmt::Display for PlayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DevicesFailed(msg) | Self::ArtworkFailed(msg) | Self::Output(msg) => {
                f.write_str(msg)
            }
            Self::Unavailable(msg) | Self::Invalid(msg) => f.write_str(msg),
            Self::Suspended => f.write_str("Playback is paused while the computer sleeps."),
            Self::Superseded => f.write_str("Transport operation superseded."),
        }
    }
}

impl std::error::Error for PlayerError {}

impl From<PlayerError> for AppError {
    fn from(error: PlayerError) -> Self {
        error.into_app_error()
    }
}

impl From<String> for PlayerError {
    fn from(msg: String) -> Self {
        Self::Output(msg)
    }
}

impl From<&'static str> for PlayerError {
    fn from(msg: &'static str) -> Self {
        Self::Output(msg.to_owned())
    }
}
