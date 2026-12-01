use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceDto {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub supports_exclusive: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTrackEntry {
    pub job_id: u64,
    pub file_id: u64,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub thumbnail: Option<String>,
    pub duration_secs: u32,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<f64>,
    pub is_preview: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalPathMode {
    #[default]
    Shared,
    BitPerfect,
    FallbackShared,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalPathDto {
    pub mode: SignalPathMode,
    pub pcm_bitrate_kbps: Option<u32>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<u32>,
    pub fallback_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerPlaybackState {
    #[default]
    Idle,
    Playing,
    Paused,
    Loading,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerSnapshot {
    pub state: PlayerPlaybackState,
    pub queue: Vec<LocalTrackEntry>,
    pub index: usize,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub device: Option<String>,
    pub bit_perfect_requested: bool,
    pub signal_path: SignalPathDto,
    pub error: Option<String>,
}

impl Default for PlayerSnapshot {
    fn default() -> Self {
        Self {
            state: PlayerPlaybackState::Idle,
            queue: Vec::new(),
            index: 0,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.7,
            device: None,
            bit_perfect_requested: false,
            signal_path: SignalPathDto::default(),
            error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerTick {
    pub position_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum PlayerEvent {
    Snapshot(PlayerSnapshot),
    Tick(PlayerTick),
}
