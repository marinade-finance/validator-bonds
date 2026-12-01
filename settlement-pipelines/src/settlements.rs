use anyhow::anyhow;
use log::{debug, error, info};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::pubkey::Pubkey;
use std::sync::Arc;
use validator_bonds::state::config::{find_bonds_withdrawer_authority, Config};
use validator_bonds::state::settlement::{find_settlement_staker_authority, Settlement};
use validator_bonds_common::cli_result::CliError;

use crate::CONTRACT_V2_DEPLOYMENT_EPOCH;
use validator_bonds_common::settlement_claims::SettlementClaimsBitmap;
use validator_bonds_common::settlements::{
    get_bonds_for_settlements, get_settlement_claims_for_settlement_pubkeys, get_settlements,
};
use validator_bonds_common::stake_accounts::{
    collect_stake_accounts, get_clock, obtain_claimable_stake_accounts_for_settlement,
    settlement_source, CollectedStakeAccounts, SettlementSource, StakeActivation,
};

#[derive(Debug)]
pub struct ClaimableSettlementsReturn {
    pub settlement_address: Pubkey,
    pub settlement: Settlement,
    pub vote_account: Pubkey,
    pub settlement_claims_address: Pubkey,
    pub settlement_claims: SettlementClaimsBitmap,
    pub stake_accounts_lamports: u64,
    pub stake_accounts: CollectedStakeAccounts,
}

pub async fn list_claimable_settlements(
    rpc_client: Arc<RpcClient>,
    config_address: &Pubkey,
    config: &Config,
) -> Result<Vec<ClaimableSettlementsReturn>, CliError> {
    let clock = get_clock(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;
    let current_epoch = clock.epoch;
    let current_slot = clock.slot;

    let (withdraw_authority, _) = find_bonds_withdrawer_authority(config_address);

    let all_settlements = get_settlements(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;

    let claimable_settlements = all_settlements
        .into_iter()
        .filter(|(settlement_address, settlement)| {
            let is_epoch_in_range = current_epoch <= settlement.epoch_created_for + config.epochs_to_claim_settlement;
            let is_slot_past_threshold = current_slot >= settlement.slot_created_at + config.slots_to_start_settlement_claiming;
            info!(
                "Settlement {} epoch_created_for: {}, current_epoch: {}, epochs_to_claim_settlement: {}, slot_created_at: {}, slots_to_start_settlement_claiming: {}, is_epoch_in_range: {}, is_slot_past_threshold: {}",
                settlement_address,
                settlement.epoch_created_for,
                current_epoch,
                config.epochs_to_claim_settlement,
                settlement.slot_created_at,
                config.slots_to_start_settlement_claiming,
                is_epoch_in_range,
                is_slot_past_threshold
            );

            is_epoch_in_range && is_slot_past_threshold
        }).collect::<Vec<(Pubkey, Settlement)>>();

    let stake_accounts =
        collect_stake_accounts(rpc_client.clone(), Some(&withdraw_authority), None)
            .await
            .map_err(CliError::retry_able)?;
    info!(
        "For config {} existing {} stake accounts",
        config_address,
        stake_accounts.len()
    );

    // settlement addr, settlement claims addr, bitmap
    let claimable_settlement_claims = get_settlement_claims_for_settlement_pubkeys(
        rpc_client.clone(),
        &claimable_settlements
            .iter()
            .map(|(a, _)| *a)
            .collect::<Vec<_>>(),
    )
    .await
    .map_err(CliError::retry_able)?
        .into_iter().zip(claimable_settlements)
        .filter_map(|((settlement_pubkey, claims_pubkey, claims), (s_addr, settlement))|
        {
            assert_eq!(settlement_pubkey, s_addr);
            if let Some(claims) = claims {
                Some(Ok((settlement_pubkey, settlement, claims_pubkey, claims)))
            } else {
                let error_msg = format!("[list_claimable]: No SettlementClaims account {} for an existing Settlement {}/epoch {}",
                                        claims_pubkey,
                                        settlement_pubkey,
                                        settlement.epoch_created_for
                );
                if settlement.epoch_created_for < CONTRACT_V2_DEPLOYMENT_EPOCH {
                    info!("{error_msg}");
                    None
                } else {
                    Some(Err(CliError::Critical(anyhow!("CRITICAL {error_msg}"))))
                }
            }
        })
        .collect::<Result<Vec<(Pubkey, Settlement, Pubkey, SettlementClaimsBitmap)>, CliError>>()?;

    let bonds = get_bonds_for_settlements(
        rpc_client.clone(),
        &claimable_settlement_claims
            .iter()
            .map(|(settlement_pubkey, settlement, _, _)| (*settlement_pubkey, settlement.clone()))
            .collect::<Vec<_>>(),
    )
    .await
    .map_err(CliError::retry_able)?;
    let claimable_settlement_claims = claimable_settlement_claims
        .into_iter()
        .zip(bonds)
        .filter_map(
            |((settlement_address, settlement, claims_address, claims), (bond_address, bond))| {
                let Some(bond) = bond else {
                    error!(
                        "[list_claimable]: Bond {bond_address} of Settlement {settlement_address} not found, not claimable"
                    );
                    return None;
                };
                Some((
                    settlement_address,
                    settlement,
                    bond.vote_account,
                    claims_address,
                    claims,
                ))
            },
        )
        .collect::<Vec<_>>();

    let claimable_stakes = obtain_claimable_stake_accounts_for_settlement(
        stake_accounts,
        config_address,
        claimable_settlement_claims
            .iter()
            .map(|(settlement_pubkey, _, vote_account, _, _)| (*settlement_pubkey, *vote_account))
            .collect(),
        rpc_client.clone(),
    )
    .await
    .map_err(CliError::retry_able)?;

    let results = claimable_settlement_claims
        .into_iter()
        .filter_map(
            |(
                settlement_address,
                settlement,
                vote_account,
                settlement_claims_address,
                settlement_claims,
            )| {
                if let Some((stake_accounts_lamports, stake_accounts)) =
                    claimable_stakes.get(&settlement_address)
                {
                    if stake_accounts.is_empty() {
                        debug!(
                            "No stake accounts for settlement {} (epoch: {}), not claimable",
                            settlement_address,
                            settlement.epoch_created_for
                        );
                        None
                    } else {
                        Some(ClaimableSettlementsReturn {
                            settlement_address,
                            settlement,
                            vote_account,
                            settlement_claims_address,
                            settlement_claims,
                            stake_accounts_lamports: *stake_accounts_lamports,
                            stake_accounts: stake_accounts.clone(),
                        })
                    }
                } else {
                    // no settlement found in the map then not claimable
                    debug!(
                        "Settlement {} (epoch: {}) not claimable stake accounts in map (probably stakes are not deactivated yet)",
                        settlement_address,
                        settlement.epoch_created_for
                    );
                    None
                }
            },
        )
        .collect();

    Ok(results)
}

pub async fn load_expired_settlements(
    rpc_client: Arc<RpcClient>,
    config_address: &Pubkey,
    config: &Config,
) -> anyhow::Result<Vec<(Pubkey, Settlement)>> {
    let clock = get_clock(rpc_client.clone()).await?;
    let current_epoch = clock.epoch;

    let all_settlements = get_settlements(rpc_client.clone()).await?;

    let bonds_for_settlements =
        get_bonds_for_settlements(rpc_client.clone(), &all_settlements).await?;

    assert_eq!(all_settlements.len(), bonds_for_settlements.len());
    debug!(
        "Current epoch: {}, all settlements: {}",
        current_epoch,
        all_settlements.len()
    );

    let filtered_settlements: (Vec<_>, Vec<_>) = all_settlements.into_iter().zip(bonds_for_settlements)
        .filter(|((settlement_address, settlement), (_, bond))| {
            let is_for_config = bond.as_ref().is_some_and(|b| b.config == *config_address);
            let is_expired = current_epoch > settlement.epoch_created_for + config.epochs_to_claim_settlement;

        debug!(
            "Settlement {} epoch_created_for: {}, current_epoch: {}, epochs_to_claim_settlement: {}, is_for_config: {}, is_expired: {}",
            settlement_address,
            settlement.epoch_created_for,
            current_epoch,
            config.epochs_to_claim_settlement,
            is_for_config,
            is_expired,
        );

        is_for_config && is_expired
    })
        .unzip();

    Ok(filtered_settlements.0)
}

pub struct SettlementRefundPubkeys {
    pub split_rent_collector: Pubkey,
    pub split_rent_refund_account: Pubkey,
}

/// Checking settlement account for refund pubkeys
/// and returns data usable for closing the Settlement
pub async fn obtain_settlement_closing_refunds(
    rpc_client: Arc<RpcClient>,
    settlement_address: &Pubkey,
    settlement: &Settlement,
    bonds_withdrawer_authority: &Pubkey,
    vote_account: Option<&Pubkey>,
    stake_activation: &StakeActivation,
    stake_account_rent: u64,
) -> anyhow::Result<SettlementRefundPubkeys> {
    let (settlement_staker_authority, _) = find_settlement_staker_authority(settlement_address);
    let (split_rent_collector, split_rent_refund_account) = {
        if let Some(split_rent_collector) = settlement.split_rent_collector {
            let vote_account = vote_account.ok_or_else(|| {
                anyhow!(
                    "To close settlement {settlement_address}, rent must be returned (collector: {split_rent_collector}), but its bond {} was not found",
                    settlement.bond
                )
            })?;
            let split_rent_refund_accounts = collect_stake_accounts(
                rpc_client.clone(),
                Some(bonds_withdrawer_authority),
                Some(&settlement_staker_authority),
            )
            .await;
            let split_rent_refund_accounts = if let Err(e) = split_rent_refund_accounts {
                return Err(anyhow!(
                    "For closing settlement {settlement_address} is required return rent (collector field: {split_rent_collector}), cannot find stake account to use to return rent to: {e:?}"
                ));
            } else {
                split_rent_refund_accounts?
            };
            let split_rent_accounts_msg = split_rent_refund_accounts
                .iter()
                .map(|s| s.0.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let split_rent_refund_account = if let Some(found_matching_account) =
                pick_split_rent_refund_account(
                    &split_rent_refund_accounts,
                    vote_account,
                    stake_activation,
                    settlement.split_rent_amount,
                    stake_account_rent,
                ) {
                found_matching_account
            } else {
                return Err(anyhow!(
                    "To close settlement {}, rent must be returned (collector: {}), but no funded stake account with at least {} (split rent amount) was found (found stake accounts: {})",
                    settlement_address, split_rent_collector, settlement.split_rent_amount, split_rent_accounts_msg
                ));
            };
            debug!(
                "For settlement {settlement_address} found split rent collector: {split_rent_collector}, split rent refund account: {split_rent_refund_account} from stake accounts: {split_rent_accounts_msg}"
            );
            (split_rent_collector, split_rent_refund_account)
        } else {
            // whatever existing account, NOTE: anchor does not like Pubkey::default as a mutable account
            (*settlement_address, *settlement_address)
        }
    };
    Ok(SettlementRefundPubkeys {
        split_rent_collector,
        split_rent_refund_account,
    })
}

/// The largest unlocked, fully deactivated account delegated to the bond's vote account
/// that can pay the split rent refund and stay rent exempt; ties go to the lowest pubkey.
pub fn pick_split_rent_refund_account(
    stake_accounts: &CollectedStakeAccounts,
    vote_account: &Pubkey,
    stake_activation: &StakeActivation,
    split_rent_amount: u64,
    stake_account_rent: u64,
) -> Option<Pubkey> {
    stake_accounts
        .iter()
        .filter(|(_, lamports, stake)| {
            settlement_source(stake, vote_account, stake_activation)
                == Some(SettlementSource::Deactivated)
                && lamports.saturating_sub(stake_account_rent) >= split_rent_amount
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(pubkey, _, _)| *pubkey)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::stake_history::StakeHistory;
    use solana_stake_interface::state::{Delegation, Meta, Stake, StakeStateV2};

    const SOL: u64 = 1_000_000_000;
    const EPOCH: u64 = 1014;
    const RENT: u64 = 2_282_880;
    const SPLIT_RENT: u64 = 1_666_240;

    fn delegated(voter: Pubkey, deactivation_epoch: u64, lockup_epoch: u64) -> StakeStateV2 {
        let mut meta = Meta::default();
        meta.lockup.epoch = lockup_epoch;
        StakeStateV2::Stake(
            meta,
            Stake {
                delegation: Delegation {
                    voter_pubkey: voter,
                    stake: SOL,
                    activation_epoch: EPOCH - 10,
                    deactivation_epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        )
    }

    fn at_epoch() -> StakeActivation {
        StakeActivation {
            clock: solana_sdk::clock::Clock {
                epoch: EPOCH,
                ..Default::default()
            },
            stake_history: StakeHistory::default(),
            new_rate_activation_epoch: Some(EPOCH - 1),
        }
    }

    fn pick(vote: &Pubkey, accounts: &CollectedStakeAccounts) -> Option<Pubkey> {
        pick_split_rent_refund_account(accounts, vote, &at_epoch(), SPLIT_RENT, RENT)
    }

    #[test]
    fn planted_accounts_are_never_picked() {
        let vote = Pubkey::new_unique();
        let funded = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![
            (funded, SOL + RENT + 1, delegated(vote, EPOCH - 2, 0)),
            (Pubkey::new_unique(), 50 * SOL, delegated(vote, u64::MAX, 0)),
            (
                Pubkey::new_unique(),
                50 * SOL,
                delegated(vote, EPOCH - 2, EPOCH + 1),
            ),
            (
                Pubkey::new_unique(),
                50 * SOL,
                delegated(Pubkey::new_unique(), EPOCH - 2, 0),
            ),
            (
                Pubkey::new_unique(),
                50 * SOL,
                StakeStateV2::Initialized(Meta::default()),
            ),
        ];
        assert_eq!(pick(&vote, &accounts), Some(funded));
    }

    #[test]
    fn the_largest_eligible_account_is_picked() {
        let vote = Pubkey::new_unique();
        let large = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![
            (
                Pubkey::new_unique(),
                SOL + RENT,
                delegated(vote, EPOCH - 2, 0),
            ),
            (large, 7 * SOL, delegated(vote, EPOCH - 2, 0)),
        ];
        assert_eq!(pick(&vote, &accounts), Some(large));

        let near_minimal = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![
            (
                Pubkey::new_unique(),
                SOL + RENT,
                delegated(vote, EPOCH - 2, 0),
            ),
            (near_minimal, SOL + RENT + 5, delegated(vote, EPOCH - 2, 0)),
        ];
        assert_eq!(pick(&vote, &accounts), Some(near_minimal));
    }

    #[test]
    fn nothing_is_picked_when_no_account_covers_the_refund() {
        let vote = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![(
            Pubkey::new_unique(),
            RENT + SPLIT_RENT - 1,
            delegated(vote, EPOCH - 2, 0),
        )];
        assert_eq!(pick(&vote, &accounts), None);
    }
}
