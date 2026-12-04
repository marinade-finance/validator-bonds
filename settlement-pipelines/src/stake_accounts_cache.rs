use anyhow::anyhow;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::pubkey::Pubkey;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::sync::Arc;
use validator_bonds_common::stake_accounts::{collect_stake_accounts, CollectedStakeAccounts};

static NO_STAKE_ACCOUNTS: CollectedStakeAccounts = Vec::new();

/// Stake accounts per stake authority, then per withdraw authority.
#[derive(Default)]
pub struct StakeAccountsCache {
    by_staker: HashMap<Pubkey, HashMap<Pubkey, CollectedStakeAccounts>>,
}

impl StakeAccountsCache {
    /// Stake accounts of the authority pair; the first call per staker loads all its stake accounts.
    pub async fn get(
        &mut self,
        rpc_client: Arc<RpcClient>,
        withdraw_authority: &Pubkey,
        stake_authority: &Pubkey,
    ) -> anyhow::Result<&CollectedStakeAccounts> {
        let by_withdrawer = match self.by_staker.entry(*stake_authority) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let stake_accounts = collect_stake_accounts(rpc_client, None, Some(stake_authority))
                    .await
                    .map_err(|e| {
                        anyhow!(
                            "Failed to fetch and deserialize stake accounts for claiming of staker authority {stake_authority}: {e:?}"
                        )
                    })?;
                entry.insert(group_by_withdrawer(stake_accounts))
            }
        };
        Ok(by_withdrawer
            .get(withdraw_authority)
            .unwrap_or(&NO_STAKE_ACCOUNTS))
    }
}

fn group_by_withdrawer(
    stake_accounts: CollectedStakeAccounts,
) -> HashMap<Pubkey, CollectedStakeAccounts> {
    let mut by_withdrawer: HashMap<Pubkey, CollectedStakeAccounts> = HashMap::new();
    for stake_account in stake_accounts {
        if let Some(meta) = stake_account.2.meta() {
            by_withdrawer
                .entry(meta.authorized.withdrawer)
                .or_default()
                .push(stake_account);
        }
    }
    by_withdrawer
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_stake_interface::state::{Authorized, Meta, StakeStateV2};

    fn initialized(staker: Pubkey, withdrawer: Pubkey) -> StakeStateV2 {
        StakeStateV2::Initialized(Meta {
            authorized: Authorized { staker, withdrawer },
            ..Meta::default()
        })
    }

    #[test]
    fn stake_accounts_of_a_staker_split_by_withdrawer() {
        let staker = Pubkey::new_unique();
        let (withdrawer_a, withdrawer_b) = (Pubkey::new_unique(), Pubkey::new_unique());
        let (a1, a2, b1, none) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );

        let grouped = group_by_withdrawer(vec![
            (a1, 1, initialized(staker, withdrawer_a)),
            (b1, 2, initialized(staker, withdrawer_b)),
            (none, 3, StakeStateV2::Uninitialized),
            (a2, 4, initialized(staker, withdrawer_a)),
        ]);

        let pubkeys = |withdrawer: &Pubkey| -> Vec<(Pubkey, u64)> {
            grouped[withdrawer]
                .iter()
                .map(|(pubkey, lamports, _)| (*pubkey, *lamports))
                .collect()
        };
        assert_eq!(grouped.len(), 2);
        assert_eq!(pubkeys(&withdrawer_a), vec![(a1, 1), (a2, 4)]);
        assert_eq!(pubkeys(&withdrawer_b), vec![(b1, 2)]);
    }
}
