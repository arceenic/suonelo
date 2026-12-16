use crate::player::dto::{FormatEvidence, PcmAlignment, PcmFormatDto, PcmRepresentation};
use crate::player::output::{OutputRequest, PcmTarget};
use alsa::ValueOr;
use alsa::pcm::{Access, Format, Frames, HwParams, PCM};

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
        dto.representation = PcmRepresentation::Float;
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
    apply_hw_params(pcm, req, rate, format, direct)?;
    let (actual_rate, channels, actual_format, period, buffer, can_pause) =
        verify_committed_hw_params(pcm, req, rate, format, direct)?;
    let mut dto = descriptor(actual_rate, channels, actual_format)?;
    if let Some(labels) = read_channel_layout(pcm, channels) {
        dto.channel_layout = Some(labels);
        dto.layout_evidence = FormatEvidence::Observed;
    }
    let source = super::super::source_format(req);
    if dto.channel_layout.is_some() && dto.channel_layout != source.channel_layout {
        return Err(
            "ALSA channel order differs from source; a verified channel map is required.".into(),
        );
    }
    apply_sw_params(pcm, period, buffer)?;
    Ok(Accepted {
        target: target(actual_format)?,
        period,
        buffer,
        can_pause,
        format: dto,
    })
}

fn configure_base_hw(
    pcm: &PCM,
    channels: u16,
    rate: u32,
    format: Format,
    direct: bool,
) -> Result<HwParams<'_>, String> {
    let fail = |e| format!("ALSA hw_params: {e}");
    let params = HwParams::any(pcm).map_err(fail)?;
    params.set_rate_resample(!direct).map_err(fail)?;
    params.set_access(Access::RWInterleaved).map_err(fail)?;
    params.set_channels(u32::from(channels)).map_err(fail)?;
    params.set_format(format).map_err(fail)?;
    params.set_rate(rate, ValueOr::Nearest).map_err(fail)?;
    Ok(params)
}

fn apply_hw_params(
    pcm: &PCM,
    req: &OutputRequest,
    rate: u32,
    format: Format,
    direct: bool,
) -> Result<(), String> {
    let target_period = ((i64::from(rate) / 100).max(64)) as Frames;
    let try_bounded = (|| -> Result<(), String> {
        let fail = |e| format!("ALSA hw_params: {e}");
        let params = configure_base_hw(pcm, req.channels, rate, format, direct)?;
        let period = params
            .set_period_size_near(target_period, ValueOr::Nearest)
            .map_err(fail)?;
        params
            .set_buffer_size_min(period.saturating_mul(2))
            .map_err(fail)?;
        params
            .set_buffer_size_max(period.saturating_mul(4))
            .map_err(fail)?;
        params
            .set_buffer_size_near(period.saturating_mul(3))
            .map_err(fail)?;
        pcm.hw_params(&params).map_err(fail)
    })();
    if try_bounded.is_ok() {
        return Ok(());
    }
    let mut last_err = try_bounded.err();
    for periods in [3_u32, 2, 4] {
        let attempt = (|| -> Result<(), String> {
            let fail = |e| format!("ALSA hw_params: {e}");
            let params = configure_base_hw(pcm, req.channels, rate, format, direct)?;
            params
                .set_periods(periods, ValueOr::Nearest)
                .map_err(fail)?;
            params
                .set_period_time_near(10_000, ValueOr::Nearest)
                .map_err(fail)?;
            pcm.hw_params(&params).map_err(fail)
        })();
        match attempt {
            Ok(()) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| "ALSA hw_params configuration failed.".into()))
}

fn verify_committed_hw_params(
    pcm: &PCM,
    req: &OutputRequest,
    rate: u32,
    format: Format,
    direct: bool,
) -> Result<(u32, u16, Format, usize, usize, bool), String> {
    let fail = |e| format!("ALSA hw_params: {e}");
    // Query committed parameters; never report the request as device readback.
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
    Ok((
        actual_rate,
        channels,
        actual_format,
        period,
        buffer,
        actual.can_pause(),
    ))
}

fn read_channel_layout(pcm: &PCM, channels: u16) -> Option<Vec<String>> {
    let map = pcm.get_chmap().ok()?;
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
    labels.filter(|v| v.len() == usize::from(channels))
}

fn apply_sw_params(pcm: &PCM, period: usize, buffer: usize) -> Result<(), String> {
    let fail = |e| format!("ALSA sw_params: {e}");
    let sw = pcm.sw_params_current().map_err(fail)?;
    sw.set_start_threshold(period as i64).map_err(fail)?;
    sw.set_avail_min((buffer.saturating_sub(period * 2) + period) as i64)
        .map_err(fail)?;
    pcm.sw_params(&sw).map_err(fail)?;
    pcm.prepare().map_err(fail)?;
    Ok(())
}
