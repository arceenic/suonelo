use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DebugLogVerbosity {
    #[default]
    Minimal = 0,
    Standard = 1,
    Verbose = 2,
}

impl DebugLogVerbosity {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Standard,
            2 => Self::Verbose,
            _ => Self::Minimal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Verbose => "verbose",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DebugLogConfig {
    pub enabled: bool,
    pub verbosity: DebugLogVerbosity,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStatus {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogCategory {
    Login,
    Search,
    Api,
    Playback,
    Settings,
    Download,
    Lyrics,
    System,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    pub schema: u8,
    pub ts_ms: u64,
    pub app_version: String,
    pub status: LogStatus,
    pub category: LogCategory,
    pub verbosity: DebugLogVerbosity,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Map<String, Value>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DateRangePreset {
    AllTime,
    Last24Hours,
    Last7Days,
    Last30Days,
    Custom,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugLogExportFilter {
    pub preset: DateRangePreset,
    pub start_ts_ms: Option<u64>,
    pub end_ts_ms: Option<u64>,
    pub include_info: bool,
    pub include_warning: bool,
    pub include_error: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugLogStatusDto {
    pub has_entries: bool,
    pub entry_count: u64,
    pub master_bytes: u64,
    pub backup_count: u64,
    pub last_write_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugLogExportCountDto {
    pub matching_count: u64,
    pub total_count: u64,
    pub skipped_corrupt_lines: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugLogExportResultDto {
    pub exported_count: u64,
    pub bytes_written: u64,
    pub path: String,
}
