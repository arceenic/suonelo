use super::{OutputRequest, PcmTarget, WaveFormatSpec, com, wa};
use crate::player::dto::{FormatEvidence, PcmAlignment, PcmFormatDto, PcmRepresentation};
use crate::player::output::negotiation::{RankKey, integer_format, rank_with_source};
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

fn layout_from_mask(mask: u32) -> Option<Vec<String>> {
    if mask == 0 {
        return None;
    }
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
    Some(
        LABELS
            .iter()
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, label)| (*label).to_string())
            .collect(),
    )
}

pub(super) fn describe(spec: WaveFormatSpec) -> PcmFormatDto {
    let (wave, valid, mask) = match spec {
        WaveFormatSpec::Extensible(ext) => (
            ext.Format,
            // SAFETY: `ext` is an initialized `WAVEFORMATEXTENSIBLE`; `Samples` is a `u16` union.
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
    let mut format = integer_format(
        wave.nSamplesPerSec,
        wave.nChannels,
        valid as u8,
        wave.wBitsPerSample as u8,
        alignment,
    );
    let float = match spec {
        WaveFormatSpec::Extensible(ext) => {
            let subformat = ext.SubFormat;
            subformat == super::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        }
        WaveFormatSpec::Pcm(wave) => wave.wFormatTag == 3,
    };
    if float {
        format.representation = PcmRepresentation::Float;
    }
    if let Some(layout) = layout_from_mask(mask) {
        format.channel_layout = Some(layout);
        format.layout_evidence = FormatEvidence::Observed;
    }
    format
}

pub(super) fn shared_engine_format(client: &wa::IAudioClient) -> Option<PcmFormatDto> {
    // SAFETY: `client` is a valid `IAudioClient`; `GetMixFormat` returns a CoTaskMem pointer.
    let pointer = unsafe { client.GetMixFormat() }.ok()?;
    // SAFETY: `pointer` points to an initialized `WAVEFORMATEX` allocated by WASAPI.
    let wave = unsafe { pointer.read_unaligned() };
    let spec = if wave.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 && wave.cbSize >= 22 {
        // SAFETY: `cbSize >= 22` guarantees WASAPI allocated a full `WAVEFORMATEXTENSIBLE`.
        WaveFormatSpec::Extensible(unsafe {
            pointer.cast::<wa::WAVEFORMATEXTENSIBLE>().read_unaligned()
        })
    } else {
        WaveFormatSpec::Pcm(wave)
    };
    // SAFETY: `pointer` was allocated by `GetMixFormat` via `CoTaskMemAlloc`.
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
    let source = crate::player::output::source_format(req);
    let mut ranked: Vec<(RankKey, WaveFormatSpec, PcmTarget)> = Vec::new();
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
                let dto = describe(spec);
                if let Some(target) = crate::player::output::packing::target_for_format(&dto) {
                    ranked.push((rank_with_source(req, &source, &dto), spec, target));
                }
            }
        }
        for (bits, target) in [
            (16, PcmTarget::S16Le),
            (24, PcmTarget::S24PackedLe),
            (32, PcmTarget::S32Le),
        ] {
            let spec = WaveFormatSpec::Pcm(make_pcm(rate, req.channels, bits));
            let dto = describe(spec);
            ranked.push((rank_with_source(req, &source, &dto), spec, target));
        }
    }
    ranked.sort_by_key(|(rank, _, _)| *rank);
    ranked
        .into_iter()
        .map(|(_, spec, target)| (spec, target))
        .collect()
}

fn aligned_buffer_duration(frames: u32, rate: u32) -> i64 {
    let rate = u128::from(rate.max(1));
    ((u128::from(frames) * 10_000_000 + rate / 2) / rate).min(i64::MAX as u128) as i64
}

fn init_exclusive_once(
    device: &wa::IMMDevice,
    spec: &WaveFormatSpec,
    event_driven: bool,
    duration: i64,
    periodicity: i64,
) -> Result<(wa::IAudioClient, u32), HRESULT> {
    let flags = if event_driven {
        wa::AUDCLNT_STREAMFLAGS_EVENTCALLBACK
    } else {
        0
    };
    let wfx = spec.as_ptr();
    // SAFETY: `device` is a valid `IMMDevice` and COM is initialized on this thread.
    let mut client: wa::IAudioClient =
        unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
    // SAFETY: `wfx` points to a valid `WAVEFORMATEX`/`WAVEFORMATEXTENSIBLE` for exclusive mode.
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
            // SAFETY: `client` was initialized above.
            let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
            Ok((client, frames))
        }
        Err(err) if err.code() == wa::AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
            // SAFETY: `GetBufferSize` returns the aligned frame count after `BUFFER_SIZE_NOT_ALIGNED`.
            let frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
            let aligned = aligned_buffer_duration(frames, spec.sample_rate());
            drop(client);
            // SAFETY: Reactivating a fresh `IAudioClient` on `device` after aligned buffer size query.
            client = unsafe { device.Activate(com::CLSCTX_ALL, None) }.map_err(|e| e.code())?;
            let p = if event_driven { aligned } else { 0 };
            // SAFETY: `wfx` remains valid and `aligned` matches the hardware-aligned buffer duration.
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
            // SAFETY: `client` was initialized above.
            let final_frames = unsafe { client.GetBufferSize() }.map_err(|e| e.code())?;
            Ok((client, final_frames))
        }
        Err(err) => Err(err.code()),
    }
}

pub(super) fn init_exclusive(
    device: &wa::IMMDevice,
    spec: &WaveFormatSpec,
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
        match init_exclusive_once(device, spec, true, *period, *period) {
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
    let (client, frames) = init_exclusive_once(device, spec, false, pull_dur, 0).map_err(|hr| {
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
