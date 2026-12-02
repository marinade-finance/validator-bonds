use crate::sam_meta::ValidatorSamMeta;
use crate::settlement_config::{FeeConfig, FeePercentages, SettlementConfig};
use anyhow::{anyhow, ensure};
use log::info;
use rust_decimal::prelude::*;
use rust_decimal::Decimal;
use settlement_common::settlement_collection::{Settlement, SettlementClaim, SettlementReason};
use settlement_common::settlement_details::{
    BidTooLowPenaltyDetails, BlacklistPenaltyDetails, BondRiskFeeDetails, SettlementDetails,
};
use settlement_common::stake_meta_index::StakeMetaIndex;
use solana_sdk::native_token::LAMPORTS_PER_SOL;
use solana_sdk::pubkey::Pubkey;
use std::collections::HashMap;

use super::{add_to_settlement_collection, SkippedValidators};

/// Total lamports across all penalty settlements (includes the Marinade/DAO
/// distributor cut for BidTooLowPenalty). Fed to the bid bisection so post-fee
/// yield accounts for penalty payouts redistributed within the ecosystem.
pub fn calculate_total_penalties(settlements: &[Settlement]) -> Decimal {
    settlements
        .iter()
        .filter(|s| {
            matches!(
                s.reason,
                SettlementReason::BidTooLowPenalty
                    | SettlementReason::BlacklistPenalty
                    | SettlementReason::BondRiskFee
            )
        })
        .map(|s| Decimal::from(s.claims_amount))
        .sum()
}

pub fn generate_penalty_settlements(
    stake_meta_index: &StakeMetaIndex,
    sam_validator_metas: &[ValidatorSamMeta],
    bid_too_low_penalty_config: &SettlementConfig,
    blacklist_penalty_config: &SettlementConfig,
    bond_risk_fee_config: &SettlementConfig,
    fee_config: &FeeConfig,
    stake_authority_filter: &dyn Fn(&Pubkey) -> bool,
) -> anyhow::Result<(Vec<Settlement>, SkippedValidators)> {
    info!("Generating penalty settlements...");

    let bid_fee_percentages = fee_config.fee_percentages();

    let mut penalty_settlement_collection = vec![];
    let mut skipped_validators: SkippedValidators = vec![];

    for validator in sam_validator_metas {
        match penalties_for_validator(
            validator,
            stake_meta_index,
            bid_too_low_penalty_config,
            blacklist_penalty_config,
            bond_risk_fee_config,
            fee_config,
            &bid_fee_percentages,
            stake_authority_filter,
        ) {
            Ok(settlements) => penalty_settlement_collection.extend(settlements),
            Err(err) => skipped_validators.push((
                validator.vote_account,
                format!("penalty settlements: {err:#}"),
            )),
        }
    }
    Ok((penalty_settlement_collection, skipped_validators))
}

#[allow(clippy::too_many_arguments)]
fn penalties_for_validator(
    validator: &ValidatorSamMeta,
    stake_meta_index: &StakeMetaIndex,
    bid_too_low_penalty_config: &SettlementConfig,
    blacklist_penalty_config: &SettlementConfig,
    bond_risk_fee_config: &SettlementConfig,
    fee_config: &FeeConfig,
    bid_fee_percentages: &FeePercentages,
    stake_authority_filter: &dyn Fn(&Pubkey) -> bool,
) -> anyhow::Result<Vec<Settlement>> {
    let mut settlements = vec![];
    if let Some(grouped_stake_metas) =
        stake_meta_index.iter_grouped_stake_metas(&validator.vote_account)
    {
        let grouped_stake_metas: Vec<_> = grouped_stake_metas.collect();
        let bid_too_low_penalty =
            validator.rev_share.bid_too_low_penalty_pmpe / Decimal::ONE_THOUSAND;
        let blacklist_penalty = validator.rev_share.blacklist_penalty_pmpe / Decimal::ONE_THOUSAND;

        // Compute total_marinade_active_stake in a single pass (no double iteration)
        let total_marinade_active_stake: u64 = grouped_stake_metas
            .iter()
            .filter(|(&(_, &stake_authority), _)| stake_authority_filter(&stake_authority))
            .flat_map(|(_, metas)| metas.iter())
            .map(|meta| meta.active_delegation_lamports)
            .sum();

        let bid_too_low_penalty_total_claim =
            Decimal::from(total_marinade_active_stake) * bid_too_low_penalty;
        let distributor_bid_too_low_penalty_claim = (bid_too_low_penalty_total_claim
            * bid_fee_percentages.max_fee)
            .to_u64()
            .ok_or_else(|| anyhow!("Failed to_u64 for distributor_bid_penalty_claim"))?;
        let stakers_bid_too_low_penalty_claim = bid_too_low_penalty_total_claim
            .to_u64()
            .ok_or_else(|| anyhow!("Failed to_u64 for stakers_bid_penalty_claim"))?
            .saturating_sub(distributor_bid_too_low_penalty_claim);
        let dao_bid_too_low_penalty_claim = (Decimal::from(distributor_bid_too_low_penalty_claim)
            * bid_fee_percentages.dao_fee_share)
            .to_u64()
            .ok_or_else(|| anyhow!("Failed to_u64 for dao_bid_penalty_claim"))?;
        let marinade_bid_too_low_penalty_claim =
            distributor_bid_too_low_penalty_claim.saturating_sub(dao_bid_too_low_penalty_claim);

        let blacklist_penalty_total_claim =
            Decimal::from(total_marinade_active_stake) * blacklist_penalty;
        let stakers_blacklist_penalty_claim = blacklist_penalty_total_claim
            .to_u64()
            .ok_or_else(|| anyhow!("Failed to_u64 for stakers_blacklist_penalty_claim"))?;

        let stakers_bond_risk_fee_claim = validator
            .values
            .as_ref()
            .map(|v| {
                (v.bond_risk_fee_sol * Decimal::from(LAMPORTS_PER_SOL))
                    .to_u64()
                    .unwrap_or(0)
            })
            .unwrap_or(0);

        let mut bid_too_low_penalty_claims = vec![];
        let mut claimed_bid_too_low_penalty_amount = 0;

        let mut blacklist_penalty_claims = vec![];
        let mut claimed_blacklist_penalty_amount = 0;

        let mut bond_risk_fee_claims = vec![];
        let mut claimed_bond_risk_fee_amount = 0;

        for (&(withdraw_authority, stake_authority), stake_metas) in grouped_stake_metas
            .iter()
            .filter(|(&(_, &stake_authority), _)| stake_authority_filter(&stake_authority))
        {
            let stake_accounts: HashMap<_, _> = stake_metas
                .iter()
                .map(|stake| (stake.pubkey, stake.active_delegation_lamports))
                .collect();
            let active_stake: u64 = stake_accounts.values().sum();
            if active_stake > 0 {
                let staker_share =
                    Decimal::from(active_stake) / Decimal::from(total_marinade_active_stake);

                let bid_penalty_claim_amount = (staker_share
                    * Decimal::from(stakers_bid_too_low_penalty_claim))
                .to_u64()
                .ok_or_else(|| anyhow!("bid_penalty_claim_amount is not representable as u64"))?;
                let blacklist_penalty_claim_amount = (staker_share
                    * Decimal::from(stakers_blacklist_penalty_claim))
                .to_u64()
                .ok_or_else(|| {
                    anyhow!("blacklist_penalty_claim_amount is not representable as u64")
                })?;
                let bond_risk_fee_claim_amount = (staker_share
                    * Decimal::from(stakers_bond_risk_fee_claim))
                .to_u64()
                .ok_or_else(|| anyhow!("bond_risk_fee_claim_amount is not representable as u64"))?;

                if bid_penalty_claim_amount > 0 {
                    bid_too_low_penalty_claims.push(SettlementClaim::staker_payout(
                        *withdraw_authority,
                        *stake_authority,
                        active_stake,
                        0,
                        bid_penalty_claim_amount,
                        stake_accounts.clone(),
                    ));
                    claimed_bid_too_low_penalty_amount += bid_penalty_claim_amount;
                }
                if blacklist_penalty_claim_amount > 0 {
                    blacklist_penalty_claims.push(SettlementClaim::staker_payout(
                        *withdraw_authority,
                        *stake_authority,
                        active_stake,
                        0,
                        blacklist_penalty_claim_amount,
                        stake_accounts.clone(),
                    ));
                    claimed_blacklist_penalty_amount += blacklist_penalty_claim_amount;
                }
                if bond_risk_fee_claim_amount > 0 {
                    bond_risk_fee_claims.push(SettlementClaim::staker_payout(
                        *withdraw_authority,
                        *stake_authority,
                        active_stake,
                        0,
                        bond_risk_fee_claim_amount,
                        stake_accounts,
                    ));
                    claimed_bond_risk_fee_amount += bond_risk_fee_claim_amount;
                }
            }
        }

        ensure!(
            claimed_bid_too_low_penalty_amount <= stakers_bid_too_low_penalty_claim,
            "Total claimed bid_penalty amount {} is bigger than stakers bid_penalty claim {} for validator {}",
            claimed_bid_too_low_penalty_amount,
            stakers_bid_too_low_penalty_claim,
            validator.vote_account
        );
        ensure!(
            claimed_blacklist_penalty_amount <= stakers_blacklist_penalty_claim,
            "Total claimed blacklist_penalty amount {} is bigger than stakers blacklist_penalty claim {} for validator {}",
            claimed_blacklist_penalty_amount,
            stakers_blacklist_penalty_claim,
            validator.vote_account
        );
        ensure!(
            claimed_bond_risk_fee_amount <= stakers_bond_risk_fee_claim,
            "Total claimed bond_risk_fee amount {} is bigger than stakers bond_risk_fee claim {} for validator {}",
            claimed_bond_risk_fee_amount,
            stakers_bond_risk_fee_claim,
            validator.vote_account
        );

        if total_marinade_active_stake > 0 {
            let bid_too_low_penalty_total_claim_u64 = bid_too_low_penalty_total_claim
                .to_u64()
                .ok_or_else(|| anyhow!("Failed to_u64 for bid_penalty_total_claim"))?;
            let authorities = fee_config.fee_authorities();
            if marinade_bid_too_low_penalty_claim > 0 {
                bid_too_low_penalty_claims.push(SettlementClaim::fee_deposit(
                    authorities.marinade_withdraw,
                    authorities.marinade_stake,
                    marinade_bid_too_low_penalty_claim,
                ));
                claimed_bid_too_low_penalty_amount += marinade_bid_too_low_penalty_claim;
            }
            if dao_bid_too_low_penalty_claim > 0 {
                bid_too_low_penalty_claims.push(SettlementClaim::fee_deposit(
                    authorities.dao_withdraw,
                    authorities.dao_stake,
                    dao_bid_too_low_penalty_claim,
                ));
                claimed_bid_too_low_penalty_amount += dao_bid_too_low_penalty_claim;
            }
            ensure!(
                claimed_bid_too_low_penalty_amount <= bid_too_low_penalty_total_claim_u64,
                "The sum of total claims {} exceeds the bid penalty amount {} for validator {}",
                claimed_bid_too_low_penalty_amount,
                bid_too_low_penalty_total_claim_u64,
                validator.vote_account
            );
        }

        // Build settlement for bid_too_low_penalty
        if !bid_too_low_penalty_claims.is_empty() {
            let bid_penalty_details = BidTooLowPenaltyDetails {
                total_marinade_active_stake,
                effective_sam_marinade_active_stake: total_marinade_active_stake,
                bid_too_low_penalty_pmpe: bid_too_low_penalty.to_string(),
                bid_too_low_penalty_total_claim: bid_too_low_penalty_total_claim.to_string(),
                distributor_bid_too_low_penalty_claim,
                stakers_bid_too_low_penalty_claim,
                dao_bid_too_low_penalty_claim,
                marinade_bid_too_low_penalty_claim,
            };
            add_to_settlement_collection(
                &mut settlements,
                bid_too_low_penalty_claims,
                claimed_bid_too_low_penalty_amount,
                SettlementReason::BidTooLowPenalty,
                validator.vote_account,
                bid_too_low_penalty_config.meta().funder.clone(),
                Some(SettlementDetails::BidTooLowPenalty(bid_penalty_details)),
            );
        }

        // Build settlement for blacklist_penalty
        if !blacklist_penalty_claims.is_empty() {
            let blacklist_penalty_details = BlacklistPenaltyDetails {
                total_marinade_active_stake,
                effective_sam_marinade_active_stake: total_marinade_active_stake,
                blacklist_penalty_pmpe: blacklist_penalty.to_string(),
                blacklist_penalty_total_claim: blacklist_penalty_total_claim.to_string(),
                stakers_blacklist_penalty_claim,
            };
            add_to_settlement_collection(
                &mut settlements,
                blacklist_penalty_claims,
                claimed_blacklist_penalty_amount,
                SettlementReason::BlacklistPenalty,
                validator.vote_account,
                blacklist_penalty_config.meta().funder.clone(),
                Some(SettlementDetails::BlacklistPenalty(
                    blacklist_penalty_details,
                )),
            );
        }

        // Build settlement for bond_risk_fee
        if !bond_risk_fee_claims.is_empty() {
            let bond_risk_fee_details = BondRiskFeeDetails {
                total_marinade_active_stake,
                effective_sam_marinade_active_stake: total_marinade_active_stake,
                bond_risk_fee_sol: validator
                    .values
                    .as_ref()
                    .map(|v| v.bond_risk_fee_sol.to_string())
                    .unwrap_or_default(),
                stakers_bond_risk_fee_claim,
            };
            add_to_settlement_collection(
                &mut settlements,
                bond_risk_fee_claims,
                claimed_bond_risk_fee_amount,
                SettlementReason::BondRiskFee,
                validator.vote_account,
                bond_risk_fee_config.meta().funder.clone(),
                Some(SettlementDetails::BondRiskFee(bond_risk_fee_details)),
            );
        }
    }
    Ok(settlements)
}
