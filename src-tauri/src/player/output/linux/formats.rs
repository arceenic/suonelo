use crate::player::dto::{FormatEvidence, PcmAlignment, PcmFormatDto};
use crate::player::output::{OutputRequest, PcmTarget};
use alsa::ValueOr;
use alsa::pcm::{Access, Format, HwParams, PCM};

pub(super) struct Accepted {
    pub format: PcmFormatDto,
    pub target: PcmTarget,
    pub period: usize,
    pub buffer: usize,
    pub can_pause: bool,
}

fn target(format: Format) -> Result<PcmTarget, String> {
    match format {
        Format::S16LE => Ok(PcmTarget::S16Le),
        Format::S243LE => Ok(PcmTarget::S24PackedLe),
        Format::S24LE => Ok(PcmTarget::S24In32LsbLe),
        Format::S32LE => Ok(PcmTarget::S32Le),
        Format::FloatLE => Ok(PcmTarget::F32Le),
        other => Err(format!("Unsupported committed ALSA format {other}")),
    }
}

pub(super) fn descriptor(rate: u32, channels: u16, format: Format) -> Result<PcmFormatDto, String> {
    let target = target(format)?;
    let mut dto = super::super::negotiation::integer_format(
        rate,
        channels,
        target.valid_bits(),
        (target.bytes_per_sample() * 8) as u8,
        if target == PcmTarget::S24In32LsbLe {
            PcmAlignment::Lsb
        } else {
            PcmAlignment::Packed
        },
    );
    if target == PcmTarget::F32Le {
        dto.representation = crate::player::dto::PcmRepresentation::Float;
    }
    Ok(dto)
}

pub(super) fn configure(
    pcm: &PCM,
    req: &OutputRequest,
    rate: u32,
    format: Format,
    direct: bool,
) -> Result<Accepted, String> {
    let fail = |e| format!("ALSA hw_params: {e}");
    let params = HwParams::any(pcm).map_err(fail)?;
    params.set_rate_resample(!direct).map_err(fail)?;
    params.set_access(Access::RWInterleaved).map_err(fail)?;
    params.set_channels(u32::from(req.channels)).map_err(fail)?;
    params.set_format(format).map_err(fail)?;
    params.set_rate(rate, ValueOr::Nearest).map_err(fail)?;
    params
        .set_period_time_near(10_000, ValueOr::Nearest)
        .map_err(fail)?;
    params
        .set_buffer_time_near(30_000, ValueOr::Nearest)
        .map_err(fail)?;
    pcm.hw_params(&params).map_err(fail)?;
    drop(params);
    // Query the committed parameters, never report the request as device readback.
    let actual = pcm.hw_params_current().map_err(fail)?;
    let actual_rate = actual.get_rate().map_err(fail)?;
    let channels = actual.get_channels().map_err(fail)? as u16;
    let actual_format = actual.get_format().map_err(fail)?;
    if direct
        && (actual_rate != rate
            || channels != req.channels
            || actual_format != format
            || actual.get_rate_resample().map_err(fail)?)
    {
        return Err(
            "ALSA committed hardware parameters differ from the negotiated candidate.".into(),
        );
    }
    let period = actual.get_period_size().map_err(fail)? as usize;
    let buffer = actual.get_buffer_size().map_err(fail)? as usize;
    if period == 0 || buffer < period * 2 || buffer > period * 4 {
        return Err("ALSA requires a committed buffer of two to four periods.".into());
    }
    let mut dto = descriptor(actual_rate, channels, actual_format)?;
    if let Ok(map) = pcm.get_chmap() {
        // snd_pcm_chmap_print's standard short labels establish actual channel order.
        {
            let text = map.to_string();
            let labels: Option<Vec<String>> = text
                .split_whitespace()
                .map(|label| match label {
                    "MONO" | "FC" => Some("front_center".into()),
                    "FL" => Some("front_left".into()),
                    "FR" => Some("front_right".into()),
                    "LFE" => Some("lfe".into()),
                    "RL" => Some("back_left".into()),
                    "RR" => Some("back_right".into()),
                    "RC" | "BC" => Some("back_center".into()),
                    "SL" => Some("side_left".into()),
                    "SR" => Some("side_right".into()),
                    _ => None,
                })
                .collect();
            if let Some(labels) = labels.filter(|v| v.len() == usize::from(channels)) {
                dto.channel_layout = Some(labels);
                dto.layout_evidence = FormatEvidence::Observed;
            }
        }
    }
    let source = super::super::source_format(req);
    if dto.channel_layout.is_some() && dto.channel_layout != source.channel_layout {
        return Err(
            "ALSA channel order differs from source; a verified channel map is required.".into(),
        );
    }
    let sw = pcm.sw_params_current().map_err(fail)?;
    sw.set_start_threshold(period as i64).map_err(fail)?;
    sw.set_avail_min((buffer.saturating_sub(period * 2) + period) as i64)
        .map_err(fail)?;
    pcm.sw_params(&sw).map_err(fail)?;
    pcm.prepare().map_err(fail)?;
    Ok(Accepted {
        target: target(actual_format)?,
        period,
        buffer,
        can_pause: actual.can_pause(),
        format: dto,
    })
}
