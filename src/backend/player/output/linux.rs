use super::{
    EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput, OutputRequest, signal_path,
};
use crate::player::dto::{AudioDeviceDto, PcmFormatDto, SignalPathMode};
use crate::player::output::negotiation::{RankKey, rank_with_source};
use alsa::Direction;
use alsa::ctl::{Ctl, DeviceIter};
use alsa::device_name::HintIter;
use alsa::pcm::{Format, PCM};
use std::collections::HashSet;

mod formats;
mod render;
mod sink;
use render::AlsaSink;

fn is_direct_hardware(id: &str) -> bool {
    id.starts_with("hw:") || id.starts_with("iec958:") || id.starts_with("hdmi:")
}

fn push_unique(out: &mut Vec<AudioDeviceDto>, seen: &mut HashSet<String>, dto: AudioDeviceDto) {
    if seen.insert(dto.id.clone()) {
        out.push(dto);
    }
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    push_unique(
        &mut out,
        &mut seen,
        AudioDeviceDto {
            id: "default".into(),
            name: "System Default (ALSA)".into(),
            is_default: true,
            supports_exclusive: false,
        },
    );
    append_card_devices(&mut out, &mut seen);
    append_hint_devices(&mut out, &mut seen);
    Ok(out)
}

fn append_card_devices(out: &mut Vec<AudioDeviceDto>, seen: &mut HashSet<String>) {
    let Ok(cards) =
        std::panic::catch_unwind(|| alsa::card::Iter::new().flatten().collect::<Vec<_>>())
    else {
        return;
    };
    for card in cards {
        let Ok(ctl) = Ctl::from_card(&card, false) else {
            continue;
        };
        let card_info = ctl.card_info().ok();
        let card_id = card_info
            .as_ref()
            .and_then(|i| i.get_id().ok())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| card.get_index().to_string());
        let card_name = card_info
            .as_ref()
            .and_then(|i| i.get_name().ok())
            .map(str::to_string)
            .or_else(|| card.get_name().ok())
            .unwrap_or_else(|| card_id.clone());
        for dev in DeviceIter::new(&ctl) {
            let Ok(info) = ctl.pcm_info(dev as u32, 0, Direction::Playback) else {
                continue;
            };
            let dev_name = info.get_name().unwrap_or("Playback").trim().to_string();
            let id = format!("hw:{card_id},{dev}");
            let name = if dev_name.is_empty() {
                card_name.clone()
            } else {
                format!("{card_name} — {dev_name}")
            };
            push_unique(
                out,
                seen,
                AudioDeviceDto {
                    id,
                    name,
                    is_default: false,
                    supports_exclusive: true,
                },
            );
        }
    }
}

fn append_hint_devices(out: &mut Vec<AudioDeviceDto>, seen: &mut HashSet<String>) {
    let Ok(hints) = HintIter::new_str(None, "pcm") else {
        return;
    };
    for h in hints {
        let Some(id) = h.name else { continue };
        if h.direction == Some(Direction::Capture) || !is_allowed_hint(&id) {
            continue;
        }
        let name = h
            .desc
            .map(|d| {
                d.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" — ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        push_unique(
            out,
            seen,
            AudioDeviceDto {
                supports_exclusive: is_direct_hardware(&id),
                id,
                name,
                is_default: false,
            },
        );
    }
}

fn is_allowed_hint(id: &str) -> bool {
    id.starts_with("iec958:") || id.starts_with("hdmi:") || matches!(id, "pipewire" | "pulse")
}

fn open_candidate(
    dev: &str,
    req: &OutputRequest,
    rate: u32,
    fmt: Format,
    exclusive: bool,
    mode: SignalPathMode,
    reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let pcm =
        PCM::new(dev, Direction::Playback, true).map_err(|e| format!("ALSA open {dev}: {e}"))?;
    let actual = formats::configure(&pcm, req, rate, fmt, exclusive)?;
    let mut path = signal_path(req, mode, reason);
    super::negotiation::accepted(&mut path, req, dev.to_string(), actual.format.clone());
    if exclusive
        && dev.starts_with("hw:")
        && let Some(session) = path.session.as_mut()
    {
        session.physical_format = Some(actual.format.clone());
    }
    let preserve = path.session.as_ref().is_some_and(|s| s.unity_gain);
    let mut sink: Box<dyn super::AudioSink> = Box::new(AlsaSink::new(pcm, &actual, preserve)?);
    if actual.format.sample_rate != req.sample_rate {
        sink = super::conversion::ConvertedSink::wrap(
            sink,
            req.sample_rate,
            actual.format.sample_rate,
            req.channels,
        )?;
    }
    Ok(OpenedOutput {
        sink,
        signal_path: path,
        volume_control: None,
    })
}

fn open_exclusive(dev: &str, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let mut rates = vec![
        req.sample_rate,
        44_100,
        48_000,
        88_200,
        96_000,
        176_400,
        192_000,
    ];
    rates.sort_unstable();
    rates.dedup();
    let source = super::source_format(req);
    let mut candidates: Vec<(RankKey, u32, Format, PcmFormatDto)> = Vec::new();
    for rate in rates {
        for fmt in [Format::S16LE, Format::S243LE, Format::S24LE, Format::S32LE] {
            let desc = formats::descriptor(rate, req.channels, fmt)?;
            candidates.push((rank_with_source(req, &source, &desc), rate, fmt, desc));
        }
    }
    candidates.sort_by_key(|(rank, _, _, _)| *rank);
    let mut first = None;
    for (_, rate, fmt, _) in candidates {
        match open_candidate(dev, req, rate, fmt, true, SignalPathMode::BitPerfect, None) {
            Ok(opened) => return Ok(opened),
            Err(error) => {
                first.get_or_insert(error);
            }
        }
    }
    Err(first.unwrap_or_else(|| "No supported ALSA hardware format.".into()))
}

fn shared_candidates(device: Option<&str>) -> Vec<String> {
    // A pinned endpoint must never silently become the system default.
    match device.filter(|d| !d.is_empty() && *d != "default") {
        Some(id) => match id.strip_prefix("hw:") {
            Some(rest) => vec![format!("plughw:{rest}"), id.to_string()],
            None => vec![id.to_string()],
        },
        None => vec!["default".into()],
    }
}

fn open_shared(
    req: &OutputRequest,
    mode: SignalPathMode,
    reason: Option<String>,
) -> Result<OpenedOutput, String> {
    let mut first = None;
    for dev in shared_candidates(req.device_id.as_deref()) {
        for fmt in [Format::FloatLE, Format::S32LE, Format::S16LE] {
            match open_candidate(&dev, req, req.sample_rate, fmt, false, mode, reason.clone()) {
                Ok(opened) => return Ok(opened),
                Err(error) => {
                    first.get_or_insert(error);
                }
            }
        }
    }
    Err(format!(
        "Selected ALSA endpoint unavailable: {}",
        first.unwrap_or_default()
    ))
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    if req.bit_perfect && req.is_lossless {
        let error = if let Some(dev) = req.device_id.as_deref().filter(|id| is_direct_hardware(id))
        {
            match open_exclusive(dev, req) {
                Ok(opened) => return Ok(opened),
                Err(error) => error,
            }
        } else {
            "Select a direct ALSA hardware endpoint for exclusive access.".into()
        };
        return open_shared(
            req,
            SignalPathMode::FallbackShared,
            Some(format!("{EXCLUSIVE_FALLBACK_REASON} {error}")),
        )
        .map_err(|shared| format!("Exclusive: {error}; shared: {shared}"));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless {
        (
            SignalPathMode::FallbackShared,
            Some(LOSSY_SHARED_REASON.into()),
        )
    } else {
        (SignalPathMode::Shared, None)
    };
    open_shared(req, mode, reason)
}
