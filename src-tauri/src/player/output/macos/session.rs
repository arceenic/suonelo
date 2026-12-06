use super::lease::{HogGuard, await_readback, equal};
use super::{GLOBAL, addr, ca, cat, cf_str, get_prop, set_prop};
use crate::player::dto::SignalPathMode;
use crate::player::output::{OpenedOutput, OutputRequest, PcmTarget, signal_path};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn configure(
    hog: &mut HogGuard,
    candidate: &super::formats::Candidate,
) -> Result<(cat::AudioStreamBasicDescription, PcmTarget), String> {
    let (stream, fmt, target) = (candidate.stream, candidate.format, candidate.target);
    hog.dirty = true; // Even a failed setter may have changed driver state.
    let status = set_prop(
        hog.dev,
        addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
        &fmt.mSampleRate,
    );
    if status != 0 {
        return Err(format!("CoreAudio nominal rate set OSStatus {status}"));
    }
    await_readback(
        || {
            get_prop::<f64>(
                hog.dev,
                addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
            )
            .is_ok_and(|rate| (rate - fmt.mSampleRate).abs() < 0.5)
        },
        "nominal rate",
    )?;
    let status = set_prop(
        stream,
        addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL),
        &fmt,
    );
    if status != 0 {
        return Err(format!(
            "CoreAudio physical stream {stream} set OSStatus {status}"
        ));
    }
    await_readback(
        || {
            get_prop(stream, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL))
                .is_ok_and(|actual| equal(&actual, &fmt))
        },
        "physical format",
    )?;
    hog.verify_owner()?;
    hog.active = Some((stream, fmt));
    Ok((
        get_prop(stream, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL))?,
        target,
    ))
}

fn prepare(
    hog: &mut HogGuard,
    candidate: &super::formats::Candidate,
    req: &OutputRequest,
) -> Result<
    (
        super::render::CoreAudioSink,
        crate::player::dto::SignalPathDto,
        u32,
    ),
    String,
> {
    let dev = hog.dev;

    let (physical, target) = configure(hog, candidate)?;
    let mut client = physical;
    client.mFormatFlags &= !cat::kAudioFormatFlagIsNonMixable;
    let mut path = signal_path(req, SignalPathMode::BitPerfect, None);
    let descriptor = super::unit::describe_client(dev, &client)?;
    super::super::negotiation::accepted(
        &mut path,
        req,
        cf_str(dev, ca::kAudioDevicePropertyDeviceUID)
            .ok_or("CoreAudio device UID readback failed")?,
        descriptor.clone(),
    );
    if let Some(session) = path.session.as_mut() {
        session.physical_format = Some(super::unit::describe_client(dev, &physical)?);
    }
    let preserve = path.session.as_ref().is_some_and(|s| s.unity_gain);
    let native = OutputRequest {
        sample_rate: descriptor.sample_rate,
        ..req.clone()
    };
    let sink = super::unit::build(
        dev,
        client,
        target,
        &native,
        preserve,
        Some(hog.callbacks_stopped.clone()),
    )?;
    if !sink.client_layout_verified {
        let mut unverified = descriptor.clone();
        unverified.channel_layout = None;
        unverified.layout_evidence = crate::player::dto::FormatEvidence::Unknown;
        super::super::negotiation::accepted(
            &mut path,
            req,
            cf_str(dev, ca::kAudioDevicePropertyDeviceUID)
                .ok_or("CoreAudio UID readback failed")?,
            unverified,
        );
    }
    hog.verify_current()?;
    let rate: f64 = get_prop(dev, addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL))?;
    if (rate - client.mSampleRate).abs() > 0.5 {
        return Err("CoreAudio post-start nominal rate changed".into());
    }
    Ok((sink, path, descriptor.sample_rate))
}

pub(super) fn open_exclusive(
    dev: ca::AudioObjectID,
    req: &OutputRequest,
    callbacks_stopped: Arc<AtomicBool>,
) -> Result<OpenedOutput, String> {
    let mut hog = HogGuard::acquire(dev, callbacks_stopped)?;
    let candidates = super::formats::candidates(&hog, req)?;
    let mut first_error = None;
    for candidate in &candidates {
        match prepare(&mut hog, candidate, req) {
            Ok((mut sink, path, rate)) => {
                sink.hog = Some(hog);
                let mut boxed: Box<dyn crate::player::output::AudioSink> = Box::new(sink);
                if rate != req.sample_rate {
                    boxed = super::super::conversion::ConvertedSink::wrap(
                        boxed,
                        req.sample_rate,
                        rate,
                        req.channels,
                    )?;
                }
                return Ok(OpenedOutput {
                    sink: boxed,
                    signal_path: path,
                    volume_control: None,
                });
            }
            Err(error) => {
                first_error.get_or_insert_with(|| error.clone());
                if let Err(rollback) = hog.restore() {
                    let release = hog.release().err().unwrap_or_default();
                    return Err(format!(
                        "First failure: {}; current failure: {error}; rollback: {rollback}; release: {release}",
                        first_error.unwrap_or_default()
                    ));
                }
            }
        }
    }
    let release = hog
        .release()
        .err()
        .unwrap_or_else(|| "restored and released".into());
    Err(format!(
        "{}; rollback: {release}",
        first_error.unwrap_or_else(|| "CoreAudio has no usable physical stream".into())
    ))
}
