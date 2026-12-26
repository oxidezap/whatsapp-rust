use super::*;
use crate::client::BoundConnection;
use futures::FutureExt as _;
use std::sync::Arc;
use std::time::Duration;
use wacore::runtime::BoxFuture;
use wacore::sync_marker::MaybeSendSync;

const MAX_APPROVAL_EXCHANGES: usize = 4;

/// Owns an authenticated code invitation across a returned approval error.
/// The ADV secret is zeroized on drop and has no Debug or serialization support.
pub struct CompanionApprovalResume {
    pub(super) invitation: CompanionQr,
}

impl CompanionApprovalResume {
    /// Reuse this invitation with the original request metadata. The journal
    /// still rejects ambiguous uploads until the host reconciles their outcome.
    pub fn invitation(&self) -> &CompanionQr {
        &self.invitation
    }
}

pub(super) fn validate_additional_indexes(indexes: &[u32]) -> Result<(), PrimaryManagementError> {
    if indexes.len() > 4096 {
        return Err(PrimaryManagementError::Invalid(
            "additional key-index capacity",
        ));
    }
    Ok(())
}

/// A host must back each advertised capability with its real credential flow or
/// confirmation UI. This callback runs under the approval operation lock; do
/// not re-enter primary mutation APIs from it. Dropping the future does not
/// prove that platform work or a separate credential registration was undone.
pub trait CompanionApprovalHandler: MaybeSendSync + 'static {
    fn support(&self) -> PairingChallengeSupport;
    fn complete<'a>(
        &'a self,
        client: &'a Client,
        challenge: &'a PairingChallenge,
    ) -> BoxFuture<'a, Result<PairingChallengeCompletion, PrimaryManagementError>>;
}

pub(crate) struct ApprovalChallengeProfile {
    handler: Arc<dyn CompanionApprovalHandler>,
    support: PairingChallengeSupport,
    timeout: Duration,
}

impl ApprovalChallengeProfile {
    pub(crate) fn new(
        handler: Arc<dyn CompanionApprovalHandler>,
        timeout: Duration,
    ) -> Result<Self, wacore::mobile::MobileSessionError> {
        if timeout.is_zero() {
            return Err(wacore::mobile::MobileSessionError::InvalidProfile(
                "approval challenge timeout",
            ));
        }
        Ok(Self {
            support: handler.support(),
            handler,
            timeout,
        })
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        2 * size_of::<usize>() + size_of_val(self.handler.as_ref())
    }
}

pub(super) fn validate_pending_continuation(
    pending: &PendingOperation,
) -> Result<(), PrimaryManagementError> {
    if (pending.stage == PrimaryOperationStage::AwaitingContinuation)
        != pending.continuation.is_some()
        || matches!(
            pending.stage,
            PrimaryOperationStage::Prepared | PrimaryOperationStage::AwaitingContinuation
        ) && pending.device_jid.is_some()
    {
        return Err(PrimaryManagementError::Invalid(
            "pending continuation state",
        ));
    }
    if let Some(continuation) = &pending.continuation {
        continuation.validate()?;
    }
    let all = PairingChallengeSupport::default()
        .with(PairingChallengeKind::PasskeyCreate)
        .with(PairingChallengeKind::Friction);
    PairingChallengeResponse::new(all, pending.completed_challenges.clone())?;
    Ok(())
}

fn required(continuation: PairDeviceContinuation) -> PrimaryManagementError {
    PrimaryManagementError::ApprovalContinuationRequired(Box::new(continuation))
}

impl MobilePrimaryApi<'_> {
    pub(super) fn validate_pending_invitation(
        &self,
        invitation: &CompanionQr,
    ) -> Result<PendingOperation, PrimaryManagementError> {
        self.client.mobile_primary()?;
        let pending = self
            .state()?
            .1
            .pending
            .ok_or(PrimaryManagementError::Invalid("no pending approval"))?;
        if !bool::from(
            pending
                .reference
                .as_slice()
                .ct_eq(invitation.reference().as_bytes()),
        ) || !bool::from(
            pending
                .peer_identity
                .as_bytes()
                .ct_eq(invitation.identity_public_key().as_bytes()),
        ) || !bool::from(
            pending
                .noise_public
                .as_bytes()
                .ct_eq(invitation.noise_public_key().as_bytes()),
        ) {
            return Err(PrimaryManagementError::Invalid(
                "pending invitation mismatch",
            ));
        }
        let issued = waproto::codec::adv_signed_device_identity_hmac_decode(
            pending.issued_identity.as_slice(),
        )
        .map_err(|_| PrimaryManagementError::Invalid("pending identity envelope"))?;
        let details = issued
            .details
            .as_deref()
            .ok_or(PrimaryManagementError::Invalid("pending identity envelope"))?;
        let actual = issued
            .hmac
            .as_deref()
            .ok_or(PrimaryManagementError::Invalid("pending identity envelope"))?;
        let expected = wacore::libsignal::crypto::hmac_sha256_two_part(
            invitation.adv_secret_key().as_bytes(),
            details,
            b"",
        );
        if !bool::from(actual.ct_eq(expected.as_slice())) {
            return Err(PrimaryManagementError::Invalid(
                "pending invitation secret mismatch",
            ));
        }
        Ok(pending)
    }

    pub(super) async fn link_invitation_locked<R: Rng + CryptoRng>(
        &self,
        invitation: &CompanionQr,
        request: &CompanionLinkRequest<'_>,
        scope: &BoundConnection<'_>,
        rng: &mut R,
    ) -> Result<Jid, PrimaryManagementError> {
        if self.state()?.1.pending.is_some() {
            self.client.persistence_manager.flush().await?;
            self.validate_pending_invitation(invitation)?;
        } else {
            self.prepare_qr_locked(
                invitation,
                request.timestamp_seconds,
                request.additional_indexes,
                rng,
                Some(scope),
            )
            .await?;
        }
        let profile = self
            .client
            .primary_mobile_session()
            .and_then(|session| session.approval_challenges());
        let support =
            profile.map_or_else(PairingChallengeSupport::default, |profile| profile.support);
        let mut answered = PairingChallengeSupport::default();
        for _ in 0..MAX_APPROVAL_EXCHANGES {
            scope
                .ensure_current()
                .map_err(|_| PrimaryManagementError::StaleConnection)?;
            let pending = self.validate_pending_invitation(invitation)?;
            if let Some(continuation) = pending.continuation {
                match &continuation {
                    PairDeviceContinuation::CorrectTimestamp { timestamp_seconds } => {
                        if pending.timestamp_corrected {
                            return Err(required(continuation));
                        }
                        self.correct_pending_timestamp(
                            invitation,
                            *timestamp_seconds,
                            request.additional_indexes,
                            scope,
                            rng,
                        )
                        .await?;
                    }
                    PairDeviceContinuation::CompleteChallenges { challenges } => {
                        let Some(profile) = profile else {
                            return Err(required(continuation));
                        };
                        let outstanding: Vec<_> = challenges
                            .iter()
                            .filter(|challenge| {
                                !pending
                                    .completed_challenges
                                    .iter()
                                    .any(|completed| completed.kind() == challenge.kind())
                            })
                            .collect();
                        if outstanding.is_empty()
                            || outstanding.iter().any(|challenge| {
                                !support.contains(challenge.kind())
                                    || answered.contains(challenge.kind())
                            })
                        {
                            return Err(required(continuation));
                        }
                        for challenge in outstanding {
                            scope
                                .ensure_current()
                                .map_err(|_| PrimaryManagementError::StaleConnection)?;
                            let work = wacore::runtime::timeout(
                                &*self.client.runtime,
                                profile.timeout,
                                profile.handler.complete(self.client, challenge),
                            )
                            .fuse();
                            let closed = wacore::runtime::wait_for_shutdown(&scope.shutdown).fuse();
                            futures::pin_mut!(work, closed);
                            let completion = futures::select_biased! {
                                _ = closed => return Err(PrimaryManagementError::StaleConnection),
                                result = work => result.map_err(|_| PrimaryManagementError::ApprovalChallengeTimedOut)??,
                            };
                            scope
                                .ensure_current()
                                .map_err(|_| PrimaryManagementError::StaleConnection)?;
                            if completion.kind() != challenge.kind() {
                                return Err(PrimaryManagementError::Invalid(
                                    "challenge completion kind mismatch",
                                ));
                            }
                            answered = answered.with(challenge.kind());
                            self.store_challenge_completion(
                                invitation, challenge, completion, scope,
                            )
                            .await?;
                        }
                    }
                    _ => return Err(required(continuation)),
                }
            }
            match self
                .upload_prepared_outcome_locked(
                    request.server,
                    request.client_props.clone(),
                    request.pem.clone(),
                    Some(scope),
                    support,
                )
                .await?
            {
                PairDeviceOutcome::Acknowledged(acknowledged) => return Ok(acknowledged.device_jid),
                PairDeviceOutcome::Continue(_) => {}
                _ => {
                    return Err(PrimaryManagementError::Invalid(
                        "unsupported approval outcome",
                    ));
                }
            }
        }
        let pending = self.validate_pending_invitation(invitation)?;
        Err(required(pending.continuation.ok_or(
            PrimaryManagementError::Invalid("approval exchange limit"),
        )?))
    }

    async fn store_challenge_completion(
        &self,
        invitation: &CompanionQr,
        expected: &PairingChallenge,
        completion: PairingChallengeCompletion,
        scope: &BoundConnection<'_>,
    ) -> Result<(), PrimaryManagementError> {
        self.client.persistence_manager.flush().await?;
        self.validate_pending_invitation(invitation)?;
        let (binding, mut journal, _) = self.state()?;
        let pending = journal
            .pending
            .as_mut()
            .ok_or(PrimaryManagementError::Invalid("no pending approval"))?;
        let Some(PairDeviceContinuation::CompleteChallenges { challenges }) =
            pending.continuation.as_mut()
        else {
            return Err(PrimaryManagementError::Invalid(
                "approval continuation changed",
            ));
        };
        if !challenges.contains(expected) {
            return Err(PrimaryManagementError::Invalid(
                "approval continuation changed",
            ));
        }
        pending
            .completed_challenges
            .retain(|old| old.kind() != completion.kind());
        pending.completed_challenges.push(completion);
        challenges.retain(|challenge| {
            !pending
                .completed_challenges
                .iter()
                .any(|completed| completed.kind() == challenge.kind())
        });
        if challenges.is_empty() {
            pending.continuation = None;
            pending.stage = PrimaryOperationStage::Prepared;
        }
        self.save_in_scope(binding, &journal, Some(scope)).await
    }

    async fn correct_pending_timestamp<R: Rng + CryptoRng>(
        &self,
        invitation: &CompanionQr,
        timestamp_seconds: u64,
        additional_indexes: &[u32],
        scope: &BoundConnection<'_>,
        rng: &mut R,
    ) -> Result<(), PrimaryManagementError> {
        let now_seconds = u64::try_from(self.client.runtime.wall_time_millis())
            .map_err(|_| PrimaryManagementError::Invalid("primary clock"))?
            / 1000;
        validate_pairing_timestamp(timestamp_seconds, now_seconds)?;
        let observed = self.query_current_devices_in_scope(Some(scope)).await?;
        self.validate_pending_invitation(invitation)?;
        let (binding, mut journal, accounts) = self.state()?;
        let pending = journal
            .pending
            .as_ref()
            .ok_or(PrimaryManagementError::Invalid("no pending approval"))?;
        if observed.high_water > pending.key_index {
            journal.retain_observed_companions(&observed, &accounts);
            journal.apply_observed(&observed);
            self.save_in_scope(binding, &journal, Some(scope)).await?;
            return Err(PrimaryManagementError::Invalid(
                "unsafe timestamp correction",
            ));
        }
        if pending.timestamp_corrected
            || pending.continuation
                != Some(PairDeviceContinuation::CorrectTimestamp { timestamp_seconds })
            || timestamp_seconds < observed.advertised_timestamp
            || observed
                .devices
                .iter()
                .any(|(_, index)| *index == pending.key_index)
        {
            return Err(PrimaryManagementError::Invalid(
                "unsafe timestamp correction",
            ));
        }
        let index = pending.key_index;
        journal.retain_observed_companions(&observed, &accounts);
        journal.apply_observed(&observed);
        let mut indexes: Vec<_> = journal
            .live_indexes
            .iter()
            .copied()
            .chain(additional_indexes.iter().copied())
            .chain([0, index])
            .collect();
        indexes.sort_unstable();
        indexes.dedup();
        let device = self.client.persistence_manager.get_device_snapshot();
        let identity = build_signed_companion_identity(
            &device.identity_key,
            invitation.identity_public_key(),
            invitation.adv_secret_key(),
            &IdentityParameters {
                raw_id: journal.raw_id,
                timestamp_seconds,
                key_index: index,
                valid_indexes: &indexes,
                default_encoding: if journal.explicit_defaults {
                    AdvDefaultEncoding::Explicit
                } else {
                    AdvDefaultEncoding::Omit
                },
            },
            rng,
        )?;
        let pending = journal
            .pending
            .as_mut()
            .ok_or(PrimaryManagementError::Invalid("no pending approval"))?;
        pending.issued_identity = identity.device_identity;
        pending.signed_indexes = identity.key_index_list;
        pending.timestamp_seconds = timestamp_seconds;
        pending.timestamp_corrected = true;
        pending.continuation = None;
        pending.stage = PrimaryOperationStage::Prepared;
        // An explicit correction may replace an unaccepted local timestamp, but
        // cannot regress a freshly authenticated server list or recycle an index.
        journal.key_index_timestamp = timestamp_seconds;
        self.save_in_scope(binding, &journal, Some(scope)).await
    }
}
