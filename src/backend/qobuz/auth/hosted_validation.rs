use super::{
    AccessMode, AuthPhase, Candidates, Credentials, SessionSummary, SigningProbe, SigningProbes,
    app_pair_rejected, normalized_credentials, probe_candidate, signing_inconclusive, valid_app_id,
    verify_discovered_offer,
};
use crate::{
    qobuz::{QobuzClient, QobuzError, TokenTransport, zeroize_replace},
    recovery::RetryBudget,
};
fn resolve_hosted_candidates(
    effective: &mut Credentials,
    discovered: Option<Candidates>,
) -> Result<Candidates, QobuzError> {
    if effective.transport != TokenTransport::HeaderOnly {
        return Err(app_pair_rejected());
    }
    if let Some(candidates) = discovered {
        return Ok(candidates);
    }
    if valid_app_id(&effective.app_id) && !effective.app_secret.is_empty() {
        return Ok(Candidates {
            app_id: effective.app_id.clone(),
            secrets: vec![std::mem::take(&mut effective.app_secret)],
        });
    }
    Err(app_pair_rejected())
}

impl QobuzClient {
    pub(super) async fn validate_hosted(
        &self,
        input: &Credentials,
        discovered: Option<Candidates>,
        mut on_phase: impl FnMut(AuthPhase) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        let mut effective = normalized_credentials(input.clone())?;
        let candidates = resolve_hosted_candidates(&mut effective, discovered)?;
        zeroize_replace(&mut effective.app_id, &candidates.app_id);
        on_phase(AuthPhase::VerifyingIdentity);
        let (account_id, summary) = self.account_identity(&effective).await?;
        on_phase(AuthPhase::ProbingStream);
        self.probe_hosted_secrets(effective, candidates, account_id, summary)
            .await
    }

    async fn probe_hosted_secrets(
        &self,
        mut effective: Credentials,
        candidates: Candidates,
        account_id: String,
        mut summary: SessionSummary,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        let budget = RetryBudget::validation();
        let mut probes = SigningProbes::new();
        let mut inconclusive = false;
        let mut preview_secret = None;
        for secret in &candidates.secrets {
            if probes.remaining == 0 {
                break;
            }
            zeroize_replace(&mut effective.app_secret, secret);
            let credentials = &effective;
            let budget = &budget;
            let outcome = probe_candidate(
                &mut probes,
                |track_id: String, format_id| async move {
                    let offer = self
                        .signed_stream_request_with_budget(
                            &track_id,
                            format_id,
                            credentials,
                            budget,
                        )
                        .await;
                    verify_discovered_offer(offer, format_id)
                },
                || self.alternate_signing_tracks(credentials, budget),
            )
            .await?;
            match outcome {
                SigningProbe::Verified => {
                    effective.access_mode = AccessMode::Full;
                    if summary.tier_label.is_none() {
                        summary.tier_label = Some("Studio".to_owned());
                    }
                    return Ok((effective, account_id, summary));
                }
                SigningProbe::Preview => {
                    preview_secret.get_or_insert(secret);
                }
                SigningProbe::Unavailable => inconclusive = true,
                SigningProbe::Rejected => (),
            }
        }
        if let Some(secret) = preview_secret {
            zeroize_replace(&mut effective.app_secret, secret);
            effective.access_mode = AccessMode::Preview;
            summary.tier_label = Some("MP3 previews".to_owned());
            return Ok((effective, account_id, summary));
        }
        if inconclusive {
            Err(signing_inconclusive())
        } else {
            Err(app_pair_rejected())
        }
    }
}
