use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTransportKind {
    #[default]
    Unknown,
    Wired,
    Bluetooth,
    AirPlay,
    Virtual,
    SystemMixer,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BluetoothCodec {
    #[default]
    Unknown,
    Sbc,
    Aac,
    Aptx,
    AptxHd,
    AptxLossless,
    Ldac,
    Lc3,
}

impl BluetoothCodec {
    /// Fail-safe rule: only positively confirmed lossless Bluetooth codecs unlock Exclusive Mode.
    pub const fn supports_bit_perfect(self) -> bool {
        matches!(self, Self::AptxLossless)
    }

    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::Sbc => Some("SBC"),
            Self::Aac => Some("AAC"),
            Self::Aptx => Some("aptX"),
            Self::AptxHd => Some("aptX HD"),
            Self::AptxLossless => Some("aptX Lossless"),
            Self::Ldac => Some("LDAC"),
            Self::Lc3 => Some("LC3"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceDto {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub supports_exclusive: bool,
    pub transport_kind: AudioTransportKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_codec: Option<BluetoothCodec>,
    pub exclusive_unavailable_reason: Option<String>,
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalPathMode {
    #[default]
    Shared,
    BitPerfect,
    FallbackShared,
    ExclusiveUnverified,
    ConvertedExclusive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatEvidence {
    Observed,
    Inferred,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PcmRepresentation {
    SignedInteger,
    Float,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PcmAlignment {
    Packed,
    Msb,
    Lsb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputAccess {
    Shared,
    Exclusive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Exact,
    Converted,
    Shared,
    Unverified,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcmFormatDto {
    pub sample_rate: u32,
    pub channels: u16,
    pub channel_layout: Option<Vec<String>>,
    pub layout_evidence: FormatEvidence,
    pub valid_bits: u8,
    pub container_bits: u8,
    pub representation: PcmRepresentation,
    pub alignment: PcmAlignment,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSessionDto {
    pub id: u64,
    pub requested_device: Option<String>,
    pub requested_exclusive: bool,
    pub device_id: Option<String>,
    pub access: OutputAccess,
    pub outcome: SessionOutcome,
    pub accepted_format: Option<PcmFormatDto>,
    pub format_scope: OutputFormatScope,
    pub shared_engine_format: Option<PcmFormatDto>,
    pub physical_format: Option<PcmFormatDto>,
    pub format_evidence: FormatEvidence,
    pub processing: Vec<String>,
    pub decoder_exact_capable: bool,
    pub unity_gain: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hardware_volume_control: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback_to_system_default: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormatScope {
    ClientStream,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockQuality {
    Device,
    RenderedMinusQueue,
    Estimated,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentationClockDto {
    pub quality: ClockQuality,
    pub source_frame: Option<u64>,
    pub source_sample_rate: Option<u32>,
    pub submitted_frames: Option<u64>,
    pub rendered_frames: Option<u64>,
    pub downstream_queue_frames: Option<u64>,
    pub converter_delay_frames: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerTrackIdentity {
    pub job_id: u64,
    pub file_id: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalPathDto {
    pub mode: SignalPathMode,
    pub pcm_bitrate_kbps: Option<u32>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<u32>,
    pub fallback_reason: Option<String>,
    pub source: Option<PcmFormatDto>,
    pub session: Option<OutputSessionDto>,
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
    #[serde(skip)]
    pub(crate) checkpoint_origin: Option<(u64, PlayerTrackIdentity, u64, u32)>,
    pub revision: u64,
    pub command_id: u64,
    pub generation: u64,
    pub track: Option<PlayerTrackIdentity>,
    pub clock: PresentationClockDto,
    pub state: PlayerPlaybackState,
    pub queue: Vec<LocalTrackEntry>,
    pub index: usize,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(skip)]
    pub(crate) pinned_device_transport: Option<AudioTransportKind>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_device_absent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_device_reconnecting: bool,
    pub bit_perfect_requested: bool,
    pub signal_path: SignalPathDto,
    pub error: Option<String>,
}

impl Default for PlayerSnapshot {
    fn default() -> Self {
        Self {
            checkpoint_origin: None,
            revision: 0,
            command_id: 0,
            generation: 0,
            track: None,
            clock: PresentationClockDto::default(),
            state: PlayerPlaybackState::Idle,
            queue: Vec::new(),
            index: 0,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.7,
            device: None,
            device_name: None,
            pinned_device_transport: None,
            pinned_device_absent: false,
            pinned_device_reconnecting: false,
            bit_perfect_requested: false,
            signal_path: SignalPathDto::default(),
            error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerTick {
    pub command_id: u64,
    pub generation: u64,
    pub track: Option<PlayerTrackIdentity>,
    pub clock: PresentationClockDto,
    pub position_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerGainAck {
    pub session_id: Option<u64>,
    pub generation: u64,
    pub track: Option<PlayerTrackIdentity>,
    pub volume: f32,
    pub effective_gain: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerCheckpoint {
    pub generation: u64,
    pub track: Option<PlayerTrackIdentity>,
    pub position_ms: u64,
    pub clock: PresentationClockDto,
    pub device: Option<String>,
    pub bit_perfect_requested: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerNoticeKind {
    FallbackShared,
    PinnedDisconnectedToDefault,
    PinnedReconnected,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerNotice {
    pub id: u64,
    pub kind: PlayerNoticeKind,
    pub dedupe_key: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum PlayerEvent {
    Snapshot(Box<PlayerSnapshot>),
    Tick(PlayerTick),
    DevicesChanged(Vec<AudioDeviceDto>),
    Notice(PlayerNotice),
}

impl PlayerSnapshot {
    /// Assign publication order while holding the snapshot lock, before IPC delivery can race.
    pub fn publish(&mut self) -> Self {
        self.revision += 1;
        self.clone()
    }

    pub(crate) fn remember_origin(&mut self, frame: u64, rate: u32) {
        if let Some(track) = self.track {
            self.checkpoint_origin = Some((self.generation, track, frame, rate));
        }
    }

    pub fn checkpoint(&self) -> PlayerCheckpoint {
        let mut clock = self.clock;
        if clock.source_frame.is_none()
            && let Some((generation, track, frame, rate)) = self.checkpoint_origin
            && generation == self.generation
            && Some(track) == self.track
        {
            clock.source_frame = Some(frame);
            clock.source_sample_rate = Some(rate);
        }
        PlayerCheckpoint {
            generation: self.generation,
            track: self.track,
            position_ms: self.position_ms,
            clock,
            device: self.device.clone(),
            bit_perfect_requested: self.bit_perfect_requested,
        }
    }
}
