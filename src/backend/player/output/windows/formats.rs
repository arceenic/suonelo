use super::{OutputRequest, PcmTarget, WaveFormatSpec, com, wa};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::core::{GUID, HRESULT};
pub(super) fn channel_mask(ch: u16) -> u32 {
    match ch {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3f,
        7 => 0x70f,
        8 => 0x63f,
        _ => 0,
    }
}

pub(super) fn make_extensible(
    rate: u32,
    ch: u16,
    container: u16,
    valid: u16,
    subformat: GUID,
    mask: u32,
) -> wa::WAVEFORMATEXTENSIBLE {
    let align = ch * (container / 8);
    wa::WAVEFORMATEXTENSIBLE {
        Format: wa::WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: ch,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: container,
            cbSize: 22,
        },
        Samples: wa::WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: valid,
        },
        dwChannelMask: mask,
        SubFormat: subformat,
    }
}

fn make_pcm(rate: u32, ch: u16, bits: u16) -> wa::WAVEFORMATEX {
    let align = ch * (bits / 8);
    wa::WAVEFORMATEX {
        wFormatTag: wa::WAVE_FORMAT_PCM as u16,
        nChannels: ch,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(align),
        nBlockAlign: align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

pub(super) fn describe(spec: WaveFormatSpec) -> crate::player::dto::PcmFormatDto {
    use crate::player::dto::{FormatEvidence, PcmAlignment};
    let (wave, valid, mask) = match spec {
        WaveFormatSpec::Extensible(ext) => (
            ext.Format,
            unsafe { ext.Samples.wValidBitsPerSample },
            ext.dwChannelMask,
        ),
        // Legacy WAVEFORMATEX establishes only the unambiguous mono/stereo order.
        WaveFormatSpec::Pcm(wave) => (
            wave,
            wave.wBitsPerSample,
            if wave.nChannels <= 2 {
                channel_mask(wave.nChannels)
            } else {
                0
            },
        ),
    };
    let alignment = if wave.wBitsPerSample > valid {
        PcmAlignment::Msb
    } else {
        PcmAlignment::Packed
    };
    let mut format = crate::player::output::negotiation::integer_format(
        wave.nSamplesPerSec,
        wave.nChannels,
        valid as u8,
        wave.wBitsPerSample as u8,
        alignment,
    );
    let float = match spec {
        WaveFormatSpec::Extensible(ext) => {
            let subtype = ext.SubFormat;
            subtype == super::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        }
        WaveFormatSpec::Pcm(wave) => wave.wFormatTag == 3,
    };
    if float {
        format.representation = crate::player::dto::PcmRepresentation::Float;
    }
    if mask != 0 {
        const LABELS: [&str; 11] = [
            "front_left",
            "front_right",
            "front_center",
            "lfe",
            "back_left",
            "back_right",
            "front_left_center",
            "front_right_center",
            "back_center",
            "side_left",
            "side_right",
        ];
        format.channel_layout = Some(
            LABELS
                .iter()
                .enumerate()
                .filter(|(bit, _)| mask & (1 << bit) != 0)
                .map(|(_, label)| (*label).to_string())
                .collect(),
        );
        format.layout_evidence = FormatEvidence::Observed;
    }
    format
}

pub(super) fn shared_engine_format(
    client: &wa::IAudioClient,
) -> Option<crate::player::dto::PcmFormatDto> {
    let pointer = unsafe { client.GetMixFormat() }.ok()?;
    let wave = unsafe { pointer.read_unaligned() };
    let spec = if wave.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 && wave.cbSize >= 22 {
        WaveFormatSpec::Extensible(unsafe {
            pointer.cast::<wa::WAVEFORMATEXTENSIBLE>().read_unaligned()
        })
    } else {
        WaveFormatSpec::Pcm(wave)
    };
    unsafe { com::CoTaskMemFree(Some(pointer.cast())) };
    let supported = match spec {
        WaveFormatSpec::Extensible(ext) => {
            let subtype = ext.SubFormat;
            subtype == KSDATAFORMAT_SUBTYPE_PCM || subtype == super::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        }
        WaveFormatSpec::Pcm(wave) => {
            wave.wFormatTag == wa::WAVE_FORMAT_PCM as u16 || wave.wFormatTag == 3
        }
    };
    let format = describe(spec);
    (supported
        && format.sample_rate > 0
        && format.channels > 0
        && format.valid_bits > 0
        && format.valid_bits <= format.container_bits)
        .then_some(format)
}

pub(super) fn exclusive_candidates(req: &OutputRequest) -> Vec<(WaveFormatSpec, PcmTarget)> {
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
    let mut candidates = Vec::new();
    for rate in rates {
        for (container, valid) in [(16, 16), (24, 24), (32, 24), (32, 32), (32, 16)] {
            for mask in [channel_mask(req.channels), 0] {
                let spec = WaveFormatSpec::Extensible(make_extensible(
                    rate,
                    req.channels,
                    container,
                    valid,
                    KSDATAFORMAT_SUBTYPE_PCM,
                    mask,
                ));
                if let Some(target) =
                    crate::player::output::packing::target_for_format(&describe(spec))
                {
                    candidates.push((spec, target));
                }
            }
        }
        for (bits, target) in [
            (16, PcmTarget::S16Le),
            (24, PcmTarget::S24PackedLe),
            (32, PcmTarget::S32Le),
        ] {
            candidates.push((
                WaveFormatSpec::Pcm(make_pcm(rate, req.channels, bits)),
                target,
            ));
        }
    }
    candidates
        .sort_by_key(|(spec, _)| crate::player::output::negotiation::rank(req, &describe(*spec)));
    candidates
}

fn init_exclusive_once(
    device: &wa::IMMDevice,
    wfx: *const wa::WAVEFORMATEX,
    event_driven: bool,
    duration: i64,
    periodicity: i64,
) -> Result<(wa::IAudioClient, u32), HRESULT> {
    let flags = if event_driven {
        wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK
    } else {
        0
    };
    {
        let mut client: wa::IAudioClient =
            unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
        match unsafe {
            client.Initialize(
                wa::AUDCLNT_SHAREMODE_EXCLUSIVE,
                flags,
                duration,
                periodicity,
                wfx,
                None,
            )
        } {
            Ok(()) => {
                let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                Ok((client, frames))
            }
            Err(err) if err.code() == wa::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                let rate = unsafe { (*wfx).nSamplesPerSec.max(1) };
                let aligned = ((10_000_000.0 * f64::from(frames)) / f64::from(rate) + 0.5) as i64;
                drop(client);
                client = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
                let p = if event_driven { aligned } else { 0 };
                unsafe {
                    client.Initialize(
                        wa::AUDCLNT_SHAREMODE_EXCLUSIVE,
                        flags,
                        aligned,
                        p,
                        wfx,
                        None,
                    )
                }
                .map_err(|e| e.code())?;
                let final_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
                Ok((client, final_frames))
            }
            Err(err) => Err(err.code()),
        }
    }
}

pub(super) fn init_exclusive(
    device: &wa::IMMDevice,
    wfx: *const wa::WAVEFORMATEX,
    def_p: i64,
    min_p: i64,
) -> Result<(wa::IAudioClient, u32, bool), String> {
    let mut periods = Vec::with_capacity(3);
    if def_p > 0 {
        periods.push(def_p);
    }
    if min_p > 0 && min_p != def_p {
        periods.push(min_p);
    }
    if periods.is_empty() {
        periods.push(100_000);
    }
    let mut first = None;
    for period in &periods {
        match init_exclusive_once(device, wfx, true, *period, *period) {
            Ok((client, frames)) => return Ok((client, frames, true)),
            Err(hr) => {
                first.get_or_insert(hr);
                if hr == wa::AUDCLNT_E_DEVICE_IN_USE
                    || hr == wa::AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED
                {
                    return Err(format!("Exclusive event Initialize: 0x{:08x}", hr.0 as u32));
                }
            }
        }
    }
    let pull_dur = periods[0].max(100_000).saturating_mul(4);
    let (client, frames) = init_exclusive_once(device, wfx, false, pull_dur, 0).map_err(|hr| {
        format!(
            "Exclusive event Initialize: 0x{:08x}; pull Initialize: 0x{:08x}",
            first.unwrap_or(hr).0 as u32,
            hr.0 as u32
        )
    })?;
    Ok((client, frames, false))
}

#[cfg(test)]
#[path = "formats_tests.rs"]
mod tests;
