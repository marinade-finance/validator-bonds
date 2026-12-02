use anyhow::ensure;
use log::{debug, info};
use rust_decimal::Decimal;
use settlement_common::protected_events::{ProtectedEvent, ProtectedEventCollection};
use settlement_common::settlement_collection::{
    Settlement, SettlementClaim, SettlementFunder, SettlementReason,
};
use settlement_common::settlement_config::{
    build_protected_event_matcher, SettlementConfig as PsrSettlementConfig,
};
use settlement_common::stake_meta_index::StakeMetaIndex;
use settlement_common::utils::sort_claims_deterministically;
use solana_sdk::pubkey::Pubkey;
use std::collections::HashMap;

use super::SkippedValidators;

/// Total lamports PSR settlements redistribute to stakers. PSR settlements have
/// no Marinade/DAO distributor cut, so claims_amount is the full staker payout.
pub fn calculate_total_psr_staker_claims(settlements: &[Settlement]) -> Decimal {
    settlements
        .iter()
        .filter(|s| matches!(s.reason, SettlementReason::ProtectedEvent(_)))
        .map(|s| Decimal::from(s.claims_amount))
        .sum()
}

/// Generates PSR settlements for protected events.
/// Takes settlement configs that match the ProtectedEvent types (DowntimeRevenueImpact, CommissionSamIncrease).
pub fn generate_psr_settlements(
    stake_meta_index: &StakeMetaIndex,
    protected_event_collection: &ProtectedEventCollection,
    stake_authority_filter: &dyn Fn(&Pubkey) -> bool,
    settlement_configs: &[PsrSettlementConfig],
) -> anyhow::Result<(Vec<Settlement>, SkippedValidators)> {
    ensure!(
        stake_meta_index.stake_meta_collection.epoch == protected_event_collection.epoch,
        "Protected event collection epoch {} must be same as stake meta collection epoch {}",
        protected_event_collection.epoch,
        stake_meta_index.stake_meta_collection.epoch
    );
    ensure!(
        stake_meta_index.stake_meta_collection.slot == protected_event_collection.slot,
        "Protected event collection slot {} must be same as stake meta collection slot {}",
        protected_event_collection.slot,
        stake_meta_index.stake_meta_collection.slot
    );

    let mut settlements = vec![];
    let mut skipped_validators = vec![];
    for settlement_config in settlement_configs {
        let (config_settlements, config_skipped) = generate_psr_settlements_for_config(
            stake_meta_index,
            protected_event_collection,
            stake_authority_filter,
            settlement_config,
        )?;
        settlements.extend(config_settlements);
        skipped_validators.extend(config_skipped);
    }
    Ok((settlements, skipped_validators))
}

fn generate_psr_settlements_for_config(
    stake_meta_index: &StakeMetaIndex,
    protected_event_collection: &ProtectedEventCollection,
    stake_authority_filter: &dyn Fn(&Pubkey) -> bool,
    settlement_config: &PsrSettlementConfig,
) -> anyhow::Result<(Vec<Settlement>, SkippedValidators)> {
    info!("Generating settlement claim collection type {settlement_config:?}...");

    let protected_event_matcher = build_protected_event_matcher(settlement_config);
    let matching_protected_events = protected_event_collection
        .events
        .iter()
        .filter(|event| protected_event_matcher(event));

    let mut settlement_claim_collections = vec![];
    let mut skipped_validators: SkippedValidators = vec![];

    for protected_event in matching_protected_events {
        match settle_protected_event(
            stake_meta_index,
            stake_authority_filter,
            settlement_config,
            protected_event,
        ) {
            Ok(Some(settlement)) => settlement_claim_collections.push(settlement),
            Ok(None) => {}
            Err(err) => skipped_validators.push((
                *protected_event.vote_account(),
                format!("PSR settlement: {err:#}"),
            )),
        }
    }
    Ok((settlement_claim_collections, skipped_validators))
}

fn settle_protected_event(
    stake_meta_index: &StakeMetaIndex,
    stake_authority_filter: &dyn Fn(&Pubkey) -> bool,
    settlement_config: &PsrSettlementConfig,
    protected_event: &ProtectedEvent,
) -> anyhow::Result<Option<Settlement>> {
    let Some(grouped_stake_metas) =
        stake_meta_index.iter_grouped_stake_metas(protected_event.vote_account())
    else {
        return Ok(None);
    };
    let mut claims = vec![];
    let mut claims_amount = 0;
    for ((withdraw_authority, stake_authority), stake_metas) in grouped_stake_metas {
        if !stake_authority_filter(stake_authority) {
            continue;
        }

        let stake_accounts: HashMap<_, _> = stake_metas
            .iter()
            .map(|s| (s.pubkey, s.active_delegation_lamports))
            .collect();
        let active_stake = stake_accounts.values().sum();

        let claim_amount =
            protected_event.claim_amount_in_loss_range(settlement_config, active_stake)?;

        if active_stake > 0 && claim_amount > 0 {
            claims.push(SettlementClaim::staker_payout(
                **withdraw_authority,
                **stake_authority,
                active_stake,
                0,
                claim_amount,
                stake_accounts,
            ));
            claims_amount += claim_amount;
        }
    }

    // Adding a "NULL claim" to the claims vector
    // To distinguish between Validator and Marinade funders in cases where both are funding the same amount
    // (i.e., the Merkle root would be identical), we add a 'null' claim with a zero amount
    if settlement_config.meta.funder == SettlementFunder::Marinade {
        claims.push(SettlementClaim::marker());
    }

    sort_claims_deterministically(&mut claims);

    if claims_amount >= settlement_config.kind.min_settlement_lamports() {
        Ok(Some(Settlement {
            reason: SettlementReason::ProtectedEvent(Box::new(protected_event.clone())),
            funder: settlement_config.meta.funder.clone(),
            vote_account: *protected_event.vote_account(),
            claims_count: claims.len(),
            claims_amount,
            claims,
            details: None,
            product: None,
        }))
    } else {
        debug!(
            "Skipping protected-event Settlement for vote account {} as claim amount {} is less than min settlement lamports {}",
            protected_event.vote_account(),
            claims_amount,
            settlement_config.kind.min_settlement_lamports()
        );
        Ok(None)
    }
}
