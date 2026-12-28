//! Staged account graph for device-list identity validation.

use super::*;

#[derive(Default)]
pub(super) struct StagedAccounts {
    pub(super) index: std::collections::HashMap<Jid, usize>,
    pub(super) rows: Vec<StagedAccount>,
    pub(super) rejected: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum DeviceListEvidence {
    #[default]
    None,
    Stale,
    Fresh,
}

pub(super) struct StagedAccount {
    pub(super) user: Jid,
    pub(super) identity: Option<IdentityKeyBytes>,
    pub(super) prepared: Option<IdentityKeyBytes>,
    pub(super) desired: Option<IdentityKeyBytes>,
    pub(super) rejected: bool,
    pub(super) empty: bool,
    pub(super) device_list: DeviceListEvidence,
    pub(super) offered_signed_list: bool,
    pub(super) requires_maintenance: bool,
    /// Maintenance owed only because a staged row changed the
    /// account type; a later row in the same batch can supersede
    /// that change back to the stored type, cancelling the debt.
    pub(super) type_maintenance: bool,
    /// Stored account type resolved for this address. The outer
    /// `None` is "not resolved"; the inner one is "no stored type".
    pub(super) stored_type: Option<Option<waproto::whatsapp::ADVEncryptionType>>,
    /// Effective type from rows already staged in this batch, so an
    /// unsigned flip after a signed HOSTED row is admitted exactly
    /// as final planning would retire it.
    pub(super) running_type: Option<waproto::whatsapp::ADVEncryptionType>,
    /// Running signed bound from rows already staged in this batch:
    /// a duplicate row older than an accepted row cannot win
    /// publication, so it must not cancel maintenance debt or move
    /// the running type.
    pub(super) running_bound: Option<i64>,
}

impl StagedAccounts {
    #[inline(never)]
    pub(super) fn track(&mut self, user: &Jid) -> usize {
        if let Some(index) = self.index.get(user) {
            return *index;
        }
        let index = self.rows.len();
        self.index.insert(user.clone(), index);
        self.rows.push(StagedAccount {
            user: user.clone(),
            identity: None,
            prepared: None,
            desired: None,
            rejected: false,
            empty: false,
            device_list: DeviceListEvidence::None,
            offered_signed_list: false,
            requires_maintenance: false,
            type_maintenance: false,
            stored_type: None,
            running_type: None,
            running_bound: None,
        });
        index
    }

    #[inline(never)]
    pub(super) fn reject(&mut self, user: &Jid) {
        let index = self.track(user);
        let row = &mut self.rows[index];
        if !row.rejected {
            row.rejected = true;
            self.rejected += 1;
        }
    }

    #[inline(never)]
    pub(super) fn row(&self, user: &Jid) -> Option<&StagedAccount> {
        self.index.get(user).map(|index| &self.rows[*index])
    }
    pub(super) fn permits_mapping(&self, user: &Jid) -> bool {
        self.row(user).is_none_or(|row| {
            !row.rejected && !row.empty && row.device_list != DeviceListEvidence::Stale
        })
    }

    pub(super) fn proves_historical_account(
        &self,
        user: &Jid,
        old_alias: &Jid,
        partner: Option<&Jid>,
        proposed: Option<&Jid>,
    ) -> bool {
        let fallback = partner.or_else(|| old_alias.server.is_lid_family().then_some(user));
        let Some(old_key) = account_identity::lid_slot_first(
            old_alias,
            staged_identity(self, old_alias),
            fallback.and_then(|address| staged_identity(self, address)),
        ) else {
            return false;
        };
        let mut keys = std::iter::once(user)
            .chain(proposed)
            .filter_map(|address| self.row(address))
            .flat_map(|row| {
                [row.identity, row.prepared, row.desired]
                    .into_iter()
                    .flatten()
            })
            .peekable();
        keys.peek().is_some() && keys.all(|key| key == old_key)
    }
}

// Share collection probes without changing the full JID hash/equality or
// the caller's alias priority, identity selection and rejection rules.
#[inline(never)]
pub(super) fn staged_mapping<'a>(
    mappings: &'a std::collections::HashMap<Jid, Jid>,
    user: &Jid,
) -> Option<&'a Jid> {
    mappings.get(user)
}

#[inline(never)]
pub(super) fn staged_identity(keys: &StagedAccounts, user: &Jid) -> Option<IdentityKeyBytes> {
    keys.row(user).and_then(|row| row.identity)
}

#[inline(never)]
pub(super) fn staged_rejected(rejected: &StagedAccounts, user: &Jid) -> bool {
    rejected.row(user).is_some_and(|row| row.rejected)
}
