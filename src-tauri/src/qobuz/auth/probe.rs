use super::super::{
    ApiError, QobuzError, parse_positive_id,
    stream::{MP3_FORMAT, read_mp3_preview, read_offer},
};
use super::validation_error;
use serde_json::Value;

pub(super) const PROBE_TRACK: &str = "5966783";
pub(super) const SIGNING_PROBE_LIMIT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SigningProbe {
    Verified,
    Rejected,
    Unavailable,
    Preview,
}

pub(super) struct SigningProbes {
    pub(super) remaining: usize,
    pub(super) alternatives: Option<Vec<String>>,
}

impl SigningProbes {
    pub(super) fn new() -> Self {
        Self {
            remaining: SIGNING_PROBE_LIMIT,
            alternatives: None,
        }
    }
}

pub(super) async fn probe_candidate<Offer, Tracks>(
    probes: &mut SigningProbes,
    probe: impl Fn(String, u32) -> Offer,
    load_tracks: impl FnOnce() -> Tracks,
) -> Result<SigningProbe, QobuzError>
where
    Offer: std::future::Future<Output = Result<SigningProbe, QobuzError>>,
    Tracks: std::future::Future<Output = Result<Vec<String>, QobuzError>>,
{
    let probe_formats = async |track: &str, remaining: &mut usize, saw_preview: &mut bool| {
        for format_id in [MP3_FORMAT, 6] {
            let Some(next) = remaining.checked_sub(1) else {
                break;
            };
            *remaining = next;
            match probe(track.to_owned(), format_id).await? {
                SigningProbe::Preview => *saw_preview = true,
                SigningProbe::Rejected if *saw_preview => return Ok(SigningProbe::Preview),
                SigningProbe::Unavailable => (),
                outcome => return Ok(outcome),
            }
        }
        Ok(SigningProbe::Unavailable)
    };
    let mut saw_preview = false;
    let initial = probe_formats(PROBE_TRACK, &mut probes.remaining, &mut saw_preview).await?;
    if initial != SigningProbe::Unavailable {
        return Ok(initial);
    }
    if probes.alternatives.is_none() && probes.remaining > 0 {
        probes.alternatives = Some(load_tracks().await?);
    }
    for track in probes.alternatives.as_deref().unwrap_or_default() {
        let outcome = probe_formats(track, &mut probes.remaining, &mut saw_preview).await?;
        if outcome != SigningProbe::Unavailable {
            return Ok(outcome);
        }
    }
    Ok(if saw_preview {
        SigningProbe::Preview
    } else {
        SigningProbe::Unavailable
    })
}

pub(super) fn alternate_track_ids(body: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let tracks = body["tracks"]["items"].as_array().into_iter().flatten();
    let preferred = |track: &&Value| track["streamable"].as_bool() == Some(true);
    for track in tracks
        .clone()
        .filter(preferred)
        .chain(tracks.filter(|track| !preferred(track)))
    {
        if let Some(id) = parse_positive_id(&track["id"])
            && id != PROBE_TRACK
            && !ids.contains(&id)
        {
            ids.push(id);
            if ids.len() == 2 {
                break;
            }
        }
    }
    ids
}

pub(super) fn verify_discovered_offer(
    offer: Result<Value, ApiError>,
    format_id: u32,
) -> Result<SigningProbe, QobuzError> {
    match offer {
        Ok(body)
            if body["sample"].as_bool() == Some(false)
                && read_offer(&body, 1, 2).is_ok_and(|offer| offer.format_id == format_id) =>
        {
            Ok(SigningProbe::Verified)
        }
        Ok(body) if format_id == MP3_FORMAT && read_mp3_preview(&body).is_some() => {
            Ok(SigningProbe::Preview)
        }
        Ok(_) => Ok(SigningProbe::Unavailable),
        Err(failure) if failure.error.code == "invalid_app_pair" => Ok(SigningProbe::Rejected),
        Err(failure) if validation_interrupted(failure.error.code) => {
            Err(validation_error(failure.error))
        }
        Err(failure)
            if matches!(
                failure.error.code,
                "resource_unavailable" | "quality_unavailable" | "invalid_response"
            ) =>
        {
            Ok(SigningProbe::Unavailable)
        }
        Err(_) => Err(signing_inconclusive()),
    }
}

pub(super) fn validation_interrupted(code: &str) -> bool {
    matches!(
        code,
        "rate_limit" | "api_timeout" | "network" | "invalid_token" | "missing_entitlement"
    )
}

pub(super) fn signing_inconclusive() -> QobuzError {
    QobuzError::new(
        "signing_inconclusive",
        "Your account was recognized, but Suonelo could not verify streaming access. Try signing in again shortly.",
        true,
    )
}
